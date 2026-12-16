//! The control endpoints of the desktop app.
//!
//! [`start`] is the loopback TCP server with FilmCraft's explicit credential policy, served for
//! `--control`. [`start_link`] is the Craft Link socket (`filmcraft-<pid>` under the runtime dir,
//! token handshake in craft-ipc), which is always on. [`merge`] joins their request queues.

use craft::automation::{
    args::ControlOptions,
    server::{self, Listening},
};
use craft::ui::runtime::windows::WindowHost;
use craft_ipc::LinkError;
use craft_ipc::server::{ControlSink, FrameOpen, Frames, Server, ServerConfig};
use filmcraft_ui_egui::ControlRequest;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Why the requested control server is not serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisabledWhy {
    /// No valid supplied token or token file.
    Token,
    /// The port could not be bound.
    Bind { port: u16, error: String },
}

/// The input-only session cannot be reached without a control server.
#[derive(Debug)]
pub struct ControlServerRequired(pub String);
impl std::fmt::Display for ControlServerRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "--control-input-only requires a running control server: {}", self.0)
    }
}
impl std::error::Error for ControlServerRequired {}
impl DisabledWhy {
    /// The reason as one line, for the log and status bar.
    pub fn reason(&self) -> String {
        match self {
            Self::Token => "FILMCRAFT_CONTROL_TOKEN must contain 64 random hex characters (see docs/control-protocol.md)".into(),
            Self::Bind { port, error } => format!("could not bind 127.0.0.1:{port}: {error}"),
        }
    }
}

/// A bind failure in words the user can act on.
fn bind_error_text(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::AddrInUse => "the port is already in use (another program is bound to it; pick a free port)".into(),
        _ => error.to_string(),
    }
}

/// Start the server only when an existing valid credential was supplied.
pub fn start(options: &ControlOptions, ctx: &egui::Context) -> (Receiver<ControlRequest>, Option<Listening>, Option<DisabledWhy>) {
    let port = options.port.unwrap_or_default();
    let result = match options.given_server_token() {
        Ok(token) => server::listen(port, token, WindowHost::of(ctx)).map_err(|error| DisabledWhy::Bind { port, error: bind_error_text(&error) }),
        Err(_) => Err(DisabledWhy::Token),
    };
    match result {
        Ok((rx, listening)) => {
            // Launch scripts and the look driver wait for this line, as production logged it.
            log::info!("control server listening on 127.0.0.1:{port}");
            (rx, Some(listening), None)
        }
        Err(why) => {
            log::warn!("control server disabled: {}", why.reason());
            let (_tx, rx) = channel();
            (rx, None, Some(why))
        }
    }
}

/// The link server has to outlive `start_link`, or the socket closes when the function returns.
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn server_lock() -> MutexGuard<'static, Option<Server>> {
    SERVER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Queue a push event on the running link server. Quiet when none runs.
pub fn emit(event: &str, data: Value) {
    if let Some(server) = server_lock().as_ref() {
        let _ = server.emit(event, data);
    }
}

/// Serve the Craft Link socket for `runtime` (the real runtime dir for `None`) and start the link
/// manager. Until `ready` is set both refuse a request with a retryable error instead of queueing
/// it: a queued request outlives its reply wait, and a client retry would then apply the same
/// mutation twice (#3436). A failed start is logged and nothing arrives on the queue.
pub fn start_link(runtime: Option<craft_ipc::RuntimeDir>, ctx: &egui::Context, ready: Arc<AtomicBool>) -> Receiver<ControlRequest> {
    let (tx, requests) = channel::<ControlRequest>();
    let sink = Arc::new(UiSink { tx, ctx: ctx.clone(), ready });
    let wake_ctx = ctx.clone();
    let mut window = filmcraft_link::host::Host::window(ctx.clone());
    window.runtime = runtime.clone();
    let host = filmcraft_link::host::install(window);
    // Live links: find EffectCraft once a second, attach the project's links, pull frames from it.
    let runtime_host = Arc::clone(&host);
    filmcraft_link::manager::install(filmcraft_link::manager::ManagerConfig {
        runtime: Arc::new(move || runtime_host.runtime_dir()),
        ui: Arc::clone(&sink) as Arc<dyn ControlSink>,
        wake: Arc::new(move || wake_ctx.request_repaint()),
        scan_every: filmcraft_link::manager::SCAN_EVERY,
        fetch: craft_ipc::fetch::FetchOptions::default(),
    });
    // The socket file is `filmcraft-<pid>`. Drop the previous listener before the new bind.
    let mut slot = server_lock();
    *slot = None;
    match Server::start(ServerConfig {
        app: "filmcraft".into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        instance: None,
        runtime,
        tcp_port: None,
        sink,
        activate: host.activate_handler(),
        frames: Arc::new(NoFrames),
    }) {
        Ok(server) => *slot = Some(server),
        Err(err) => log::warn!("link server failed to start: {err}"),
    }
    requests
}

/// One queue for the app out of two: each source is forwarded by a thread that ends with it.
pub fn merge(first: Receiver<ControlRequest>, second: Receiver<ControlRequest>) -> Receiver<ControlRequest> {
    let (tx, merged) = channel();
    for source in [first, second] {
        let tx: Sender<ControlRequest> = tx.clone();
        std::thread::spawn(move || {
            for request in source {
                if tx.send(request).is_err() {
                    break;
                }
            }
        });
    }
    merged
}

struct UiSink {
    tx: Sender<ControlRequest>,
    ctx: egui::Context,
    ready: Arc<AtomicBool>,
}

impl ControlSink for UiSink {
    fn submit(&self, method: String, params: Value) -> Option<Receiver<Value>> {
        if !self.ready.load(Ordering::Relaxed) {
            return None;
        }
        let (request, reply) = ControlRequest::new(method, params);
        if self.tx.send(request).is_err() {
            return None;
        }
        self.ctx.request_repaint();
        Some(reply)
    }
}

/// FilmCraft serves no frames: EffectCraft is the producer, FilmCraft only fetches.
struct NoFrames;

impl Frames for NoFrames {
    fn open(&self, _params: &serde_json::Map<String, Value>) -> Result<FrameOpen, LinkError> {
        Err(LinkError::NotReady("frames are not available".into()))
    }

    fn render(&self, _ticket: &str, _header: &Value) -> Result<(Value, Vec<u8>), LinkError> {
        Err(LinkError::NotReady("frames are not available".into()))
    }

    fn close_ticket(&self, _ticket: &str) {}
}

#[cfg(test)]
mod tests;
