//! The long-running process. It owns the probe across debug sessions so that
//! neither the connection nor the symbol index is rebuilt each time, and keeps
//! sampling for the data channel in between.

use std::io::{self, BufReader};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use engine::session::Session;
use rtt::Rtt;
use sampler::Sampler;
use serde_json::json;
use tsdb::Tsdb;

use crate::control::{ControlBus, Incoming};
use crate::dap::{Client, Dap};
use crate::diagnose::Diagnostic;
use crate::http;
use crate::launch::LaunchProfile;
use crate::preview::PreviewRuntime;
use crate::protocol::read_message;
use crate::rpc::App;

/// How often a running target is checked for a stop (DESIGN §5.5.1).
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const IDLE_CHECK: Duration = Duration::from_millis(500);

struct Shared {
    session: Arc<Mutex<Option<Session>>>,
    sampler: Arc<Sampler>,
    control: Arc<ControlBus>,
    preview: Option<Arc<PreviewRuntime>>,
    controller_active: AtomicBool,
}

impl Shared {
    fn has_explicit_run(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|p| p.has_explicit_run_keepalive())
    }
}

/// What an idle backend should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAction {
    Stay,
    ReleaseProbe,
    Exit,
}

/// Tracks how long the backend has gone unused across three separate lifetimes:
/// client debug control, explicit independent Run probe keepalive, and data
/// clients viewing history.
pub struct IdleTracker {
    limit: Duration,
    last_controller: Instant,
    last_client: Instant,
}

impl IdleTracker {
    pub fn new(limit: Duration, now: Instant) -> Self {
        Self {
            limit,
            last_controller: now,
            last_client: now,
        }
    }

    pub fn update(&mut self, controller: bool, clients: usize, now: Instant) -> IdleAction {
        self.update_with_run(controller, false, clients, now)
    }

    /// Evaluate idle policy distinguishing client debug control, explicit Run
    /// hardware keepalive, and history-only client connections.
    pub fn update_with_run(
        &mut self,
        controller: bool,
        explicit_run: bool,
        clients: usize,
        now: Instant,
    ) -> IdleAction {
        if controller || explicit_run {
            self.last_controller = now;
        }
        if clients > 0 || explicit_run {
            self.last_client = now;
        }
        let unneeded = now.duration_since(self.last_controller) >= self.limit;
        if unneeded && now.duration_since(self.last_client) >= self.limit {
            IdleAction::Exit
        } else if unneeded {
            IdleAction::ReleaseProbe
        } else {
            IdleAction::Stay
        }
    }
}

fn release_probe(shared: &Shared) {
    let mut session = shared.session.lock().expect("session lock");
    let has_broker_owner = shared
        .preview
        .as_ref()
        .is_some_and(|p| p.broker().owner().is_some());
    // Checked under the lock: a new session, CLI owner, or explicit Run takes precedence.
    if shared.controller_active.load(Ordering::SeqCst)
        || has_broker_owner
        || shared.has_explicit_run()
    {
        return;
    }
    if let Some(open) = session.take() {
        shared.sampler.unbind();
        if let Some(preview) = &shared.preview {
            preview.clear_hardware();
        }
        if let Err(error) = open.shutdown() {
            tracing::warn!("closing the probe failed: {error}");
        }
        tracing::info!("released the probe after being idle");
    }
}

fn watch_for_idle(shared: Arc<Shared>, app: Arc<App>, limit: Duration) {
    let mut tracker = IdleTracker::new(limit, Instant::now());
    loop {
        thread::sleep(IDLE_CHECK);
        let controller = shared.controller_active.load(Ordering::SeqCst)
            || shared
                .preview
                .as_ref()
                .is_some_and(|p| p.broker().owner().is_some());
        let explicit_run = shared.has_explicit_run();
        match tracker.update_with_run(controller, explicit_run, app.client_count(), Instant::now())
        {
            IdleAction::Stay => {}
            IdleAction::ReleaseProbe => release_probe(&shared),
            IdleAction::Exit => {
                release_probe(&shared);
                tracing::info!("exiting after being idle");
                std::process::exit(0);
            }
        }
    }
}

/// Serve the web UI and data channel, and DAP clients. With `idle_limit` set,
/// exit after being unused for that long; the next debug session starts a new
/// process.
pub fn serve(http_port: u16, dap_port: u16, idle_limit: Option<Duration>) -> io::Result<()> {
    serve_internal(http_port, dap_port, idle_limit, None)
}

/// Serve an isolated M1b preview-channel daemon with unified `ControlBroker`,
/// explicit Run keepalive, and preview RPC entry gating enabled.
pub fn serve_preview(profile: LaunchProfile, idle_limit: Option<Duration>) -> io::Result<()> {
    let http_port = profile.http_port;
    let dap_port = profile.dap_port;
    let preview = PreviewRuntime::default_for_profile(profile, None)
        .map_err(|err| io::Error::other(err.to_string()))?;
    serve_internal(http_port, dap_port, idle_limit, Some(preview))
}

fn serve_internal(
    http_port: u16,
    dap_port: u16,
    idle_limit: Option<Duration>,
    preview: Option<Arc<PreviewRuntime>>,
) -> io::Result<()> {
    // The default 15.6 ms tick is longer than the 5-20 ms polling periods. The
    // setting ends with the process.
    #[cfg(windows)]
    // SAFETY: takes only a value and has no preconditions.
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, dap_port))?;
    tracing::info!("listening for DAP clients on 127.0.0.1:{dap_port}");
    let session = Arc::new(Mutex::new(None));
    let tsdb_cap = if preview.is_some() {
        tsdb::PREVIEW_HOT_CAPACITY
    } else {
        tsdb::DEFAULT_CAPACITY
    };
    let sampler = Sampler::new(Arc::new(Tsdb::with_capacity(tsdb_cap)));
    let rtt = Rtt::new(sampler.tsdb().clone());
    sampler.add_listener(rtt.clone());
    let control = ControlBus::new(session.clone(), sampler.clone());
    let shared = Arc::new(Shared {
        session,
        sampler: sampler.clone(),
        control: control.clone(),
        preview: preview.clone(),
        controller_active: AtomicBool::new(false),
    });
    let app = match preview {
        Some(rt) => App::with_preview_runtime(sampler.clone(), rtt, control, rt),
        None => App::new(sampler.clone(), rtt, control),
    };
    sampler.add_listener(app.clone());
    if let Some(limit) = idle_limit {
        let shared = shared.clone();
        let app = app.clone();
        thread::Builder::new()
            .name("idle".to_owned())
            .spawn(move || watch_for_idle(shared, app, limit))?;
    }
    thread::Builder::new()
        .name("http".to_owned())
        .spawn(move || {
            if let Err(error) = http::run(app, http_port, dap_port) {
                tracing::error!("the web server stopped: {error}");
            }
        })?;

    for stream in listener.incoming() {
        let stream = stream?;
        let shared = shared.clone();
        thread::spawn(move || {
            if let Err(error) = handle_connection(stream, &shared) {
                tracing::debug!("connection ended: {error}");
            }
        });
    }
    Ok(())
}

/// Handle for an in-process HTTP + DAP daemon (ephemeral or explicit ports)
/// with deterministic graceful shutdown for integration testing.
pub struct RunningDaemon {
    http_port: u16,
    dap_port: u16,
    app: Arc<App>,
    preview: Option<Arc<PreviewRuntime>>,
    stop_flag: Arc<AtomicBool>,
    http_shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    http_thread: Option<thread::JoinHandle<()>>,
    dap_thread: Option<thread::JoinHandle<()>>,
}

impl RunningDaemon {
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    pub fn dap_port(&self) -> u16 {
        self.dap_port
    }

    pub fn app(&self) -> &Arc<App> {
        &self.app
    }

    pub fn preview(&self) -> Option<&Arc<PreviewRuntime>> {
        self.preview.as_ref()
    }

    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.dap_port));
        if let Some(tx) = self.http_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.http_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.dap_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Start an embedded HTTP + DAP daemon on `http_port` / `dap_port` (passing `0`
/// selects free localhost ephemeral ports).
pub fn start_embedded_daemon(
    http_port: u16,
    dap_port: u16,
    preview: Option<Arc<PreviewRuntime>>,
) -> io::Result<RunningDaemon> {
    start_embedded_daemon_with_session(http_port, dap_port, preview, None)
}

/// Like [`start_embedded_daemon`], reusing an already connected session and
/// its actor rather than opening a second probe on the first DAP connection.
pub fn start_embedded_daemon_with_session(
    http_port: u16,
    dap_port: u16,
    preview: Option<Arc<PreviewRuntime>>,
    initial_session: Option<Session>,
) -> io::Result<RunningDaemon> {
    let tsdb_cap = if preview.is_some() {
        tsdb::PREVIEW_HOT_CAPACITY
    } else {
        tsdb::DEFAULT_CAPACITY
    };
    start_embedded_daemon_with_sampler(
        http_port,
        dap_port,
        preview,
        initial_session,
        Sampler::new(Arc::new(Tsdb::with_capacity(tsdb_cap))),
    )
}

/// Embed a preconfigured, offline sampler with remembered Watch expressions.
/// The daemon still owns binding and all access to the session's single actor.
pub fn start_embedded_daemon_with_sampler(
    http_port: u16,
    dap_port: u16,
    preview: Option<Arc<PreviewRuntime>>,
    initial_session: Option<Session>,
    sampler: Arc<Sampler>,
) -> io::Result<RunningDaemon> {
    let http_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, http_port))?;
    let actual_http_port = http_listener.local_addr()?.port();
    let dap_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, dap_port))?;
    let actual_dap_port = dap_listener.local_addr()?.port();

    let session = Arc::new(Mutex::new(initial_session));
    let rtt = Rtt::new(sampler.tsdb().clone());
    sampler.add_listener(rtt.clone());
    let control = ControlBus::new(session.clone(), sampler.clone());
    let shared = Arc::new(Shared {
        session,
        sampler: sampler.clone(),
        control: control.clone(),
        preview: preview.clone(),
        controller_active: AtomicBool::new(false),
    });
    let app = match preview.clone() {
        Some(rt) => App::with_preview_runtime(sampler.clone(), rtt, control, rt),
        None => App::new(sampler.clone(), rtt, control),
    };
    sampler.add_listener(app.clone());

    let (tx, rx) = tokio::sync::oneshot::channel();
    let http_app = Arc::clone(&app);
    let http_thread = thread::Builder::new()
        .name("embedded-http".to_owned())
        .spawn(move || {
            if let Err(error) =
                http::run_with_listener(http_app, http_listener, actual_dap_port, rx)
            {
                tracing::error!("embedded web server stopped: {error}");
            }
        })?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let dap_stop = Arc::clone(&stop_flag);
    let dap_thread = thread::Builder::new()
        .name("embedded-dap".to_owned())
        .spawn(move || {
            for stream in dap_listener.incoming() {
                if dap_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else {
                    break;
                };
                if dap_stop.load(Ordering::SeqCst) {
                    break;
                }
                let shared = Arc::clone(&shared);
                thread::spawn(move || {
                    if let Err(error) = handle_connection(stream, &shared) {
                        tracing::debug!("embedded DAP connection ended: {error}");
                    }
                });
            }
        })?;

    Ok(RunningDaemon {
        http_port: actual_http_port,
        dap_port: actual_dap_port,
        app,
        preview,
        stop_flag,
        http_shutdown: Some(tx),
        http_thread: Some(http_thread),
        dap_thread: Some(dap_thread),
    })
}

fn reject(stream: TcpStream, reason: &str) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let client = Client::new(stream);
    if let Some(request) = read_message(&mut reader)? {
        client.respond(&request, Err(Diagnostic::from(reason)));
    }
    Ok(())
}

fn handle_connection(stream: TcpStream, shared: &Shared) -> io::Result<()> {
    if shared.controller_active.swap(true, Ordering::SeqCst) {
        return reject(
            stream,
            "another debug session is already controlling the target",
        );
    }
    if let Some(preview) = &shared.preview {
        use haltd_session::broker::{BrokerPhase, FeedbackOutcome};
        // A fresh debug connection recovers a vacant `RecoveryRequired` daemon
        // after retiring the broken session/hardware rather than wedging forever.
        if matches!(
            preview.broker().phase(),
            BrokerPhase::RecoveryRequired { .. }
        ) && preview.broker().owner().is_none()
            && !preview.has_explicit_run_keepalive()
        {
            shared.sampler.unbind();
            preview.clear_hardware();
            if let Some(broken) = shared.session.lock().expect("session lock").take() {
                let _ = broken.shutdown();
            }
            preview
                .broker()
                .reset_vacant_recovery("new DAP connection recovering after probe/session fault");
        }
        let claim = preview.on_dap_connected("dap-session");
        if !matches!(claim.outcome, FeedbackOutcome::ControlClaimed) {
            // Do not hand a warm session to an unadmitted controller. Its
            // eventual EOF is not authority to clean up someone else's probe.
            shared.controller_active.store(false, Ordering::SeqCst);
            let reason = match &claim.outcome {
                FeedbackOutcome::RecoveryRequired { reason, .. } => {
                    format!("Recovery required: {reason}")
                }
                _ => "another debug session is already controlling the target".to_owned(),
            };
            return reject(stream, &reason);
        }
    }
    let result = run_controller(stream, shared);
    if let Some(preview) = &shared.preview {
        let _ = preview.on_dap_disconnected("dap connection closed");
    }
    shared.control.set_controller(None);
    shared.controller_active.store(false, Ordering::SeqCst);
    result
}

fn run_controller(stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let cancel = Arc::new(AtomicBool::new(false));
    // The reader thread holds its own handle, so dropping ours would not close
    // the connection and the editor would wait for the adapter to exit.
    let closer = stream.try_clone()?;
    let client = Client::new(stream);
    let session = shared.session.lock().expect("session lock").take();
    let mut dap = Dap::new(
        client.clone(),
        session,
        cancel.clone(),
        shared.sampler.clone(),
    )
    .with_preview(shared.preview.clone(), Some(shared.control.clone()));

    // Requests are read on their own thread so `pause` can interrupt a step.
    let (sender, receiver) = mpsc::channel::<Incoming>();
    shared.control.set_controller(Some(sender.clone()));
    let recovery_sender = sender.clone();
    let reader_cancel = cancel;
    let preview = shared.preview.clone();
    let steps = dap.step_gate();
    let interrupts = steps.clone();
    thread::spawn(move || {
        while let Ok(Some(message)) = read_message(&mut reader) {
            if let Some(preview) = &preview {
                if let Some(response) = steps.intercept(preview, &message) {
                    client.respond(&message, response);
                    continue;
                }
            }
            let command = &message["command"];
            if command == "pause" || command == "terminate" || command == "disconnect" {
                reader_cancel.store(true, Ordering::SeqCst);
            }
            if sender.send(Incoming::Dap(message)).is_err() {
                return;
            }
        }
        // The client is gone: abandon whatever the engine is waiting for.
        reader_cancel.store(true, Ordering::SeqCst);
        let closed = json!({"command": "<closed>"});
        if let Some(preview) = &preview {
            steps.intercept(preview, &closed);
        }
        let _ = sender.send(Incoming::Dap(closed));
    });

    loop {
        dap.recover_transport(&recovery_sender);
        // A stream of status requests must not starve a detached cancellation
        // by preventing recv_timeout from ever expiring.
        if interrupts.needs_poll() {
            dap.poll();
        }
        match receiver.recv_timeout(dap.poll_wait(POLL_INTERVAL)) {
            Ok(Incoming::Recovered(result)) => dap.recovered(result),
            Ok(Incoming::Dap(request)) => {
                if request["command"] == json!("<closed>") {
                    dap.abandon();
                    break;
                }
                if !dap.handle(&request) {
                    break;
                }
            }
            Ok(Incoming::Control(command, reply)) => {
                let _ = reply.send(dap.control(command));
            }
            Err(RecvTimeoutError::Timeout) => {
                if dap.session.is_some() {
                    dap.poll();
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                dap.abandon();
                break;
            }
        }
    }
    *shared.session.lock().expect("session lock") = dap.into_session();
    let _ = closer.shutdown(Shutdown::Write);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(30);

    #[test]
    fn a_debug_session_keeps_everything() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        assert_eq!(tracker.update(true, 0, start + LIMIT * 2), IdleAction::Stay);
    }

    #[test]
    fn with_nothing_connected_the_process_exits_after_the_limit() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        assert_eq!(
            tracker.update(false, 0, start + LIMIT - Duration::from_secs(1)),
            IdleAction::Stay
        );
        assert_eq!(tracker.update(false, 0, start + LIMIT), IdleAction::Exit);
    }

    #[test]
    fn an_open_timeline_keeps_the_data_but_not_the_probe() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        assert_eq!(
            tracker.update(false, 1, start + LIMIT),
            IdleAction::ReleaseProbe
        );
        // Closing the page starts its own countdown.
        let closed = start + LIMIT;
        assert_eq!(
            tracker.update(false, 0, closed + Duration::from_secs(1)),
            IdleAction::ReleaseProbe
        );
        assert_eq!(tracker.update(false, 0, closed + LIMIT), IdleAction::Exit);
    }

    #[test]
    fn a_session_restarts_the_countdown() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        let ended = start + LIMIT * 3;
        assert_eq!(tracker.update(true, 0, ended), IdleAction::Stay);
        assert_eq!(
            tracker.update(false, 0, ended + LIMIT / 2),
            IdleAction::Stay
        );
    }

    #[test]
    fn offline_client_without_debug_session_keeps_daemon_alive_until_disconnected() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        assert_eq!(
            tracker.update(false, 1, start + LIMIT),
            IdleAction::ReleaseProbe
        );
        assert_eq!(
            tracker.update(false, 1, start + LIMIT * 5),
            IdleAction::ReleaseProbe
        );
        let closed_at = start + LIMIT * 5;
        assert_eq!(
            tracker.update(false, 0, closed_at + LIMIT - Duration::from_secs(1)),
            IdleAction::ReleaseProbe
        );
        assert_eq!(
            tracker.update(false, 0, closed_at + LIMIT),
            IdleAction::Exit
        );
    }

    #[test]
    fn explicit_run_keeps_probe_alive_past_idle_limit_until_stopped() {
        let start = Instant::now();
        let mut tracker = IdleTracker::new(LIMIT, start);
        // DAP disconnects while an explicit Run stays active far past `LIMIT`.
        assert_eq!(
            tracker.update_with_run(false, true, 0, start + LIMIT * 5),
            IdleAction::Stay
        );
        let stopped_at = start + LIMIT * 5;
        // Once explicit Run stops and one offline viewer remains, probe is released after LIMIT.
        assert_eq!(
            tracker.update_with_run(false, false, 1, stopped_at + LIMIT - Duration::from_secs(1)),
            IdleAction::Stay
        );
        assert_eq!(
            tracker.update_with_run(false, false, 1, stopped_at + LIMIT),
            IdleAction::ReleaseProbe
        );
    }
}
