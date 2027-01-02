//! HTTP front: the embedded web UI and the WebSocket upgrade (DESIGN §6.2).

use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::stream;
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::rpc::{App, CsvExportRequest, Reply, RpcError};
use crate::ws::{self, Subscriptions};

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 8;

/// Bridges a synchronous [`Write`] producer on `spawn_blocking` to an async Axum [`Body`] stream
/// with bounded backpressure (~512 KiB max in flight).
struct ChannelWriter {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    fn new(tx: mpsc::Sender<io::Result<Bytes>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(STREAM_CHUNK_BYTES),
        }
    }

    fn send_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buf, Vec::with_capacity(STREAM_CHUNK_BYTES));
        self.tx
            .blocking_send(Ok(Bytes::from(chunk)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut remaining = data;
        while !remaining.is_empty() {
            let space = STREAM_CHUNK_BYTES.saturating_sub(self.buf.len());
            if space == 0 {
                self.send_buf()?;
                continue;
            }
            let take = remaining.len().min(space);
            self.buf.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
            if self.buf.len() >= STREAM_CHUNK_BYTES {
                self.send_buf()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_buf()
    }
}

fn channel_body(rx: mpsc::Receiver<io::Result<Bytes>>) -> Body {
    Body::from_stream(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }))
}

#[derive(RustEmbed)]
#[folder = "../../webui/dist"]
struct Assets;

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("woff2") => "font/woff2",
        Some("map") | Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

fn asset(path: &str) -> Response {
    match Assets::get(path) {
        Some(file) => (
            [(header::CONTENT_TYPE, content_type(path))],
            file.data.into_owned(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn page() -> Response {
    asset("index.html")
}

async fn rtt_page() -> Response {
    asset("rtt.html")
}

async fn watch_page() -> Response {
    asset("watch.html")
}

async fn info_page() -> Response {
    asset("info.html")
}

async fn static_file(uri: Uri) -> Response {
    asset(uri.path().trim_start_matches('/'))
}

/// A web page must not be able to reach the debugger just because the browser
/// runs on this machine. Native clients send no Origin.
pub(crate) fn origin_allowed(origin: Option<&str>) -> bool {
    let Some(origin) = origin else { return true };
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(':').next().unwrap_or(rest);
    host == "127.0.0.1" || host == "localhost"
}

async fn upgrade(
    socket: WebSocketUpgrade,
    headers: HeaderMap,
    State(app): State<Arc<App>>,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !origin_allowed(origin) {
        tracing::warn!("refused a WebSocket from origin {origin:?}");
        return StatusCode::FORBIDDEN.into_response();
    }
    socket.on_upgrade(move |socket| ws::run(socket, app))
}

fn sanitize_filename(raw: Option<&str>, default_name: &str, ext: &str) -> String {
    let cleaned: String = raw
        .unwrap_or(default_name)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    let base = if trimmed.is_empty() {
        default_name
    } else {
        trimmed
    };
    if base.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
        base.to_owned()
    } else {
        format!("{base}.{ext}")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportCsvQuery {
    series_ids: Option<String>,
    t0: Option<i64>,
    t1: Option<i64>,
    zoh: Option<bool>,
    relative_time: Option<bool>,
    run_dir: Option<String>,
    hlrec_path: Option<String>,
    series_names: Option<String>,
    filename: Option<String>,
}

async fn export_csv(
    headers: HeaderMap,
    Query(query): Query<ExportCsvQuery>,
    State(app): State<Arc<App>>,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !origin_allowed(origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ids = query
        .series_ids
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter_map(|s| s.trim().parse::<u32>().ok())
        .collect();
    let series_names = query.series_names.as_deref().map(|raw| {
        raw.split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });
    let req = CsvExportRequest {
        series_ids: ids,
        t0: query.t0.unwrap_or(i64::MIN),
        t1: query.t1.unwrap_or(i64::MAX),
        zoh: query.zoh.unwrap_or(false),
        relative_time: query.relative_time.unwrap_or(true),
        run_dir: query.run_dir.or(query.hlrec_path).map(PathBuf::from),
        series_names,
    };
    let filename = sanitize_filename(query.filename.as_deref(), "haltd-export", "csv");
    let prepared = match app.prepare_csv_export(&req) {
        Ok(job) => job,
        Err(error) => return (StatusCode::BAD_REQUEST, error.message).into_response(),
    };
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(STREAM_CHANNEL_CAPACITY);
    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter::new(tx.clone());
        let res = prepared.write_to(&mut writer).and_then(|_| writer.flush());
        if let Err(err) = res {
            if err.kind() != io::ErrorKind::BrokenPipe {
                let _ = tx.blocking_send(Err(err));
            }
        }
    });
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        channel_body(rx),
    )
        .into_response()
}

async fn rpc_http(headers: HeaderMap, State(app): State<Arc<App>>, body: Bytes) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !origin_allowed(origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(val) => val,
        Err(error) => {
            let payload =
                ws::rpc_error(&Value::Null, RpcError::new(-32700, error.to_string(), None));
            return (
                StatusCode::BAD_REQUEST,
                [(header::CONTENT_TYPE, "application/json")],
                payload.to_string(),
            )
                .into_response();
        }
    };
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or("").to_owned();
    let params = request["params"].clone();
    let served = tokio::task::spawn_blocking({
        let id = id.clone();
        move || {
            let subs = Subscriptions::default();
            app.dispatch(&method, &params, &id, &subs)
        }
    })
    .await;
    let body_json = match served {
        Ok(Ok(Reply::Json(result))) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Ok(Ok(Reply::Binary(_))) => ws::rpc_error(
            &id,
            RpcError::new(
                -32000,
                "binary reply is only supported over WebSocket".to_owned(),
                None,
            ),
        ),
        Ok(Err(error)) => ws::rpc_error(&id, error),
        Err(error) => ws::rpc_error(
            &id,
            RpcError::new(-32000, format!("RPC task failed: {error}"), None),
        ),
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body_json.to_string(),
    )
        .into_response()
}

#[derive(Clone)]
struct IdentityState {
    app: Arc<App>,
    http_port: u16,
    dap_port: u16,
}

async fn identity_http(headers: HeaderMap, State(state): State<IdentityState>) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !origin_allowed(origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let channel = state.app.runtime().profile().channel.clone();
    // If the running binary was unlinked (e.g. VS Code reinstalled the same VSIX
    // into a fresh directory and deleted `*.vsctmp/bin/haltd`, taking `bin/plugins/`
    // with it), force `serve --ensure` to replace this daemon instead of reusing it.
    let exe_missing = std::env::current_exe().is_ok_and(|p| !p.exists());
    let build_id = if exe_missing {
        format!("{}-deleted", crate::BUILD_ID)
    } else {
        crate::BUILD_ID.to_owned()
    };
    let identity = crate::launch::DaemonIdentity {
        product: "haltd".to_owned(),
        channel,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: crate::launch::LAUNCH_PROTOCOL_VERSION,
        build_id,
        pid: std::process::id(),
        http_port: state.http_port,
        dap_port: state.dap_port,
        ready: true,
        activity: state.app.daemon_activity(),
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string(&identity).unwrap_or_else(|_| "{}".to_owned()),
    )
        .into_response()
}

// Allow VS Code desktop (`vscode-file://vscode-app` -> `vscode-webview://`),
// VS Code web (`https://*.vscode-cdn.net` / `*.vscode-webview.net`), and local
// loopback dev servers as ancestors because CSP `frame-ancestors` checks EVERY
// frame up to the top-level window.
const PLUGIN_UI_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'none'; img-src 'self' data:; frame-ancestors 'self' http://127.0.0.1:* http://localhost:* vscode-file: vscode-webview: https://*.vscode-cdn.net https://*.vscode-webview.net";

async fn plugin_ui_index(AxumPath(id): AxumPath<String>, State(app): State<Arc<App>>) -> Response {
    serve_plugin_ui_file(&app, &id, "index.html")
}

async fn plugin_ui_asset(
    AxumPath((id, rel)): AxumPath<(String, String)>,
    State(app): State<Arc<App>>,
) -> Response {
    let rel = if rel.is_empty() {
        "index.html"
    } else {
        rel.as_str()
    };
    serve_plugin_ui_file(&app, &id, rel)
}

fn serve_plugin_ui_file(app: &App, plugin_id: &str, rel_path: &str) -> Response {
    let Some((root, _allowed)) = app.runtime().plugins().ui_panel_root(plugin_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(builtin_name) = root.to_string_lossy().strip_prefix("builtin://") {
        let rel = if rel_path.is_empty() {
            "index.html"
        } else {
            rel_path
        };
        if rel.contains("..") || rel.starts_with('/') {
            return StatusCode::FORBIDDEN.into_response();
        }
        let asset_path = format!("builtin-plugins/{builtin_name}/{rel}");
        return match Assets::get(&asset_path) {
            Some(file) => (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type(&asset_path)),
                    (header::CONTENT_SECURITY_POLICY, PLUGIN_UI_CSP),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                file.data.into_owned(),
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let candidate_root = if root.is_file() {
        if rel_path == "index.html" || rel_path.is_empty() {
            return read_sandboxed_file(&root);
        }
        match root.parent() {
            Some(p) => p.to_path_buf(),
            None => return StatusCode::NOT_FOUND.into_response(),
        }
    } else {
        root
    };
    let Ok(canon_root) = std::fs::canonicalize(&candidate_root) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let rel = std::path::Path::new(rel_path);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let joined = canon_root.join(rel);
    let Ok(canon_file) = std::fs::canonicalize(&joined) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return StatusCode::FORBIDDEN.into_response();
    }
    read_sandboxed_file(&canon_file)
}

fn read_sandboxed_file(path: &std::path::Path) -> Response {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mime = content_type(path.to_string_lossy().as_ref());
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CONTENT_SECURITY_POLICY, PLUGIN_UI_CSP),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(crate) fn build_router(app: Arc<App>, http_port: u16, dap_port: u16) -> Router {
    let identity_state = IdentityState {
        app: Arc::clone(&app),
        http_port,
        dap_port,
    };
    Router::new()
        .route("/", get(page))
        .route("/timeline", get(page))
        .route("/rtt", get(rtt_page))
        .route("/watch", get(watch_page))
        .route("/info", get(info_page))
        .route("/plugins/{id}/ui", get(plugin_ui_index))
        .route("/plugins/{id}/ui/", get(plugin_ui_index))
        .route("/plugins/{id}/ui/{*path}", get(plugin_ui_asset))
        .route("/api/export.csv", get(export_csv))
        .route("/api/rpc", post(rpc_http))
        .route("/ws", get(upgrade))
        .fallback(static_file)
        .with_state(app)
        .route(
            "/api/identity",
            get(identity_http).with_state(identity_state),
        )
}

pub(crate) fn run(app: Arc<App>, port: u16, dap_port: u16) -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let router = build_router(app, port, dap_port);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        tracing::info!("serving the web UI on http://127.0.0.1:{port}");
        axum::serve(listener, router).await
    })
}

/// Serve HTTP on a pre-bound stdlib [`std::net::TcpListener`] until `shutdown` triggers.
pub(crate) fn run_with_listener(
    app: Arc<App>,
    listener: std::net::TcpListener,
    dap_port: u16,
    shutdown: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<()> {
    let http_port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let tokio_listener = tokio::net::TcpListener::from_std(listener)?;
        let router = build_router(app, http_port, dap_port);
        axum::serve(tokio_listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown.await;
            })
            .await
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_origins_may_connect() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some("http://127.0.0.1:47210")));
        assert!(origin_allowed(Some("http://localhost:5173")));
        assert!(!origin_allowed(Some("https://evil.example")));
        assert!(!origin_allowed(Some("http://127.0.0.1.evil.example")));
        assert!(!origin_allowed(Some("null")));
    }

    #[test]
    fn content_types_follow_the_extension() {
        assert!(content_type("a/b.js").starts_with("text/javascript"));
        assert!(content_type("a/b.mjs").starts_with("text/javascript"));
        assert_eq!(content_type("theme/bg.webp"), "image/webp");
        assert_eq!(content_type("theme/bg.png"), "image/png");
        assert_eq!(content_type("x.bin"), "application/octet-stream");
    }

    #[tokio::test]
    async fn rpc_http_enforces_origin_and_dispatches_json_rpc() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);

        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let forbidden = rpc_http(
            bad_headers,
            State(app.clone()),
            Bytes::from_static(
                br#"{"jsonrpc":"2.0","id":1,"method":"session.status","params":{}}"#,
            ),
        )
        .await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let bad_json = rpc_http(
            HeaderMap::new(),
            State(app.clone()),
            Bytes::from_static(b"{not json"),
        )
        .await;
        assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);

        let ok_resp = rpc_http(
            HeaderMap::new(),
            State(app),
            Bytes::from_static(
                br#"{"jsonrpc":"2.0","id":42,"method":"session.status","params":{}}"#,
            ),
        )
        .await;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(ok_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["id"], json!(42));
        assert_eq!(parsed["result"]["connected"], json!(false));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn export_csv_streams_rows_without_buffering_whole_response() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let s = tsdb.create_series("v_bus".to_owned(), None, None);
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);
        let origin = app.origin_ns();
        s.push(origin + 1_000_000_000, 12.25);
        s.push(origin + 2_000_000_000, 12.5);

        let resp = export_csv(
            HeaderMap::new(),
            Query(ExportCsvQuery {
                series_ids: Some(s.id().to_string()),
                t0: None,
                t1: None,
                zoh: Some(false),
                relative_time: Some(true),
                run_dir: None,
                hlrec_path: None,
                series_names: None,
                filename: Some("test.csv".to_owned()),
            }),
            State(app),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert_eq!(text, "t_s,v_bus\n0.000000000,12.25\n1.000000000,12.5\n");
    }

    #[tokio::test]
    async fn identity_http_reports_channel_ports_version_and_enforces_origin() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);

        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let forbidden = identity_http(
            bad_headers,
            State(IdentityState {
                app: app.clone(),
                http_port: crate::DEFAULT_PORT,
                dap_port: crate::DEFAULT_PORT + crate::DAP_PORT_OFFSET,
            }),
        )
        .await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let ok = identity_http(
            HeaderMap::new(),
            State(IdentityState {
                app,
                http_port: crate::DEFAULT_PORT,
                dap_port: crate::DEFAULT_PORT + crate::DAP_PORT_OFFSET,
            }),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let body = axum::body::to_bytes(ok.into_body(), 16 * 1024)
            .await
            .unwrap();
        let id: crate::launch::DaemonIdentity = serde_json::from_slice(&body).unwrap();
        assert_eq!(id.product, "haltd");
        // A custom port must not change which RPC contract the daemon advertises.
        assert_eq!(id.channel, crate::launch::DAEMON_CHANNEL);
        assert_eq!(id.http_port, crate::DEFAULT_PORT);
        assert_eq!(id.dap_port, crate::DEFAULT_PORT + crate::DAP_PORT_OFFSET);
        assert!(id.ready);
        assert!(!id.activity.is_busy());
    }

    #[test]
    fn plugin_ui_route_enforces_strict_csp_and_blocks_traversal() {
        let dir = std::env::temp_dir().join(format!("haltd-plugin-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("secret.txt"), "secret").unwrap();
        std::fs::write(dir.join("ui/index.html"), "<h1>Safe UI</h1>").unwrap();
        std::fs::write(
            dir.join("haltd-plugin.yaml"),
            r#"
schemaVersion: 1
id: com.test.ui
name: UI Demo
version: 0.1.0
role: pack
permissions: []
ui:
  title: Custom Panel
  entry: ui
  allowedRpcs: [timeline.list, control.request]
"#,
        )
        .unwrap();

        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);
        app.runtime().plugins().add_search_dir(dir.clone());
        let _ = app.runtime().plugins().discover(None);

        let (_, allowed) = app
            .runtime()
            .plugins()
            .ui_panel_root("com.test.ui")
            .unwrap();
        assert_eq!(allowed, ["timeline.list"]);
        let ok = serve_plugin_ui_file(&app, "com.test.ui", "index.html");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            ok.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
            PLUGIN_UI_CSP
        );
        assert_eq!(
            ok.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );

        let escape = serve_plugin_ui_file(&app, "com.test.ui", "../secret.txt");
        assert_eq!(escape.status(), StatusCode::FORBIDDEN);

        let missing = serve_plugin_ui_file(&app, "com.unknown.plugin", "index.html");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // Built-in FFT drawer plugin is served from embedded assets with identical CSP.
        let builtin_fft = serve_plugin_ui_file(&app, "haltd.builtin.fft", "index.html");
        assert_eq!(builtin_fft.status(), StatusCode::OK);
        assert_eq!(
            builtin_fft
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap(),
            PLUGIN_UI_CSP
        );
        assert!(PLUGIN_UI_CSP.contains("connect-src 'none'"));
        assert!(PLUGIN_UI_CSP.contains(
            "frame-ancestors 'self' http://127.0.0.1:* http://localhost:* vscode-file: vscode-webview: https://*.vscode-cdn.net https://*.vscode-webview.net"
        ));
        assert_eq!(
            builtin_fft
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            serve_plugin_ui_file(&app, "haltd.builtin.fft", "../index.html").status(),
            StatusCode::FORBIDDEN
        );

        // Disabling a built-in UI plugin must immediately block both static serving and UI RPCs.
        assert!(app
            .runtime()
            .plugins()
            .authorize_ui_rpc("haltd.builtin.fft", "analysis.spectrum")
            .is_ok());
        assert!(app
            .runtime()
            .plugins()
            .authorize_ui_rpc("haltd.builtin.fft", "control.request")
            .is_err());
        assert!(app
            .runtime()
            .plugins()
            .set_builtin_enabled("haltd.builtin.fft", false));
        assert_eq!(
            serve_plugin_ui_file(&app, "haltd.builtin.fft", "index.html").status(),
            StatusCode::NOT_FOUND
        );
        assert!(app
            .runtime()
            .plugins()
            .authorize_ui_rpc("haltd.builtin.fft", "analysis.spectrum")
            .is_err());
        assert!(app
            .runtime()
            .plugins()
            .set_builtin_enabled("haltd.builtin.fft", true));
        assert_eq!(
            serve_plugin_ui_file(&app, "haltd.builtin.fft", "index.html").status(),
            StatusCode::OK
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
