//! Budgeted export workers for the current composition. Preview retains its own
//! session and never waits on the export lock. Both use the window device.
use super::link::OpenError;
use super::link::{Client, Host, Operation};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
    atomic::{AtomicBool, Ordering},
};

struct Config {
    host: Host,
    project: PathBuf,
    sessions: Mutex<Vec<Weak<Session>>>,
}
struct Sample {
    lane: usize,
    tick: i64,
    reply: u64,
    submit: u64,
    prepare: u64,
    wait: u64,
    publish: u64,
}
struct Session {
    clients: OnceLock<Result<Vec<Mutex<Client>>, String>>,
    lanes: Lanes,
    modified: std::time::SystemTime,
    contents: Arc<[u8]>,
    diagnostics: bool,
    timings: Mutex<Vec<Sample>>,
}

/// Only idle clients can accept a new frame. Each client owns its slot
/// generation, while the export batch collects rendered frames in tick order.
#[derive(Default)]
struct Lanes {
    idle: Mutex<VecDeque<usize>>,
    ready: Condvar,
    retired: AtomicBool,
}

struct Lease<'a> {
    lanes: &'a Lanes,
    index: usize,
    completed: bool,
}

impl Lanes {
    /// Called once inside the client initialization, before any checkout.
    fn register(&self, count: usize) {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner).extend(0..count);
    }

    fn retired(&self) -> bool {
        // The renderer polls for cancellation while another lane can be busy.
        self.retired.load(Ordering::Acquire)
    }

    fn retire(&self) {
        // Serialize the transition with checkout and the condition-variable
        // wait, while keeping cancellation reads independent of this lock.
        let _idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        self.retired.store(true, Ordering::Release);
        self.ready.notify_all();
    }

    fn acquire(&self) -> Result<Lease<'_>, String> {
        self.acquire_cancellable(filmcraft_export::render_cancelled)
    }

    fn acquire_cancellable(&self, cancelled: impl Fn() -> bool) -> Result<Lease<'_>, String> {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if cancelled() {
                return Err("linked export cancelled".into());
            }
            if self.retired() {
                return Err("linked session retired".into());
            }
            if let Some(index) = idle.pop_front() {
                return Ok(Lease { lanes: self, index, completed: false });
            }
            // A lane release wakes us immediately. Cancellation only sets an
            // atomic flag, so check it even while every worker is still busy.
            idle = self.ready.wait_timeout(idle, std::time::Duration::from_millis(50)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        // A failed begin, finish or composition (including a panic) must
        // never make an unfinished slot available to a waiting renderer.
        if !self.completed {
            self.lanes.retire();
            return;
        }
        let mut idle = self.lanes.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.lanes.retired() {
            idle.push_back(self.index);
            self.lanes.ready.notify_one();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let timings = self.timings.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        if timings.is_empty() {
            return;
        }
        if let Some(path) = std::env::var_os("FILMCRAFT_LINK_EXPORT_TIMING") {
            let path = PathBuf::from(path);
            if path.is_absolute()
                && let Some(f) = (1..=128).find_map(|i| {
                    let ext = if i == 1 { "handoff.csv".into() } else { format!("{i}.handoff.csv") };
                    std::fs::File::create_new(path.with_extension(ext)).ok()
                })
            {
                use std::io::Write;
                let mut writer = std::io::BufWriter::new(f);
                let _ = writeln!(writer, "tick,reply_ns,submit_ns,prepare_ns,lock_ns,publish_ns,lane");
                for Sample { lane, tick, reply, submit, prepare, wait, publish } in timings {
                    if writeln!(writer, "{tick},{reply},{submit},{prepare},{wait},{publish},{lane}").is_err() {
                        break;
                    }
                }
            }
        }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub(super) fn install(host: Host, project: PathBuf) {
    let _ = CONFIG.set(Config { host, project, sessions: Default::default() });
}

pub(super) fn installed() -> bool {
    CONFIG.get().is_some()
}
type OpenJob = Box<dyn FnOnce(&AtomicBool) -> Result<(Vec<Client>, PathBuf), OpenError> + Send>;

/// Each export releases its own workers with its renderer pool. An older
/// preview resume must never detach a newer export's session.
pub(super) fn resume() -> Option<OpenJob> {
    let cfg = CONFIG.get()?;
    Some(Box::new(move |cancelled| {
        if cancelled.load(Ordering::Acquire) {
            return Err(OpenError::Failed("preview superseded by export".into()));
        }
        let clients = cfg.host.open(&cfg.project, Operation::ResumePreview, None, &|| cancelled.load(Ordering::Acquire))?;
        Ok((clients, cfg.project.clone()))
    }))
}

pub(super) fn shutdown() {
    if let Some(cfg) = CONFIG.get() {
        let sessions = std::mem::take(&mut *cfg.sessions.lock().unwrap_or_else(PoisonError::into_inner));
        for session in sessions.into_iter().filter_map(|s| s.upgrade()) {
            session.lanes.retire();
        }
    }
}

fn snapshot(cfg: &Config) -> Option<Vec<u8>> {
    // Match the selected EC loader. A finished scene can exceed the old
    // template limit and must still export after a successful preview.
    let limit = if cfg.host.worker.is_none() { 16 * 1024 * 1024 } else { 4 * 1024 * 1024 };
    // Both initial and post-open checks must survive a FIFO swapped in
    // between polling the revision and opening the project on Unix.
    let bytes = filmcraft_media::reader::read_regular_file_bounded(&cfg.project, limit).ok()?;
    let current = cfg.project.metadata().ok()?;
    (current.is_file() && current.len() == bytes.len() as u64).then_some(bytes)
}

impl Session {
    fn new(modified: std::time::SystemTime, contents: Vec<u8>) -> Self {
        Self {
            clients: OnceLock::new(),
            lanes: Lanes::default(),
            modified,
            contents: contents.into(),
            diagnostics: std::env::var_os("FILMCRAFT_LINK_EXPORT_TIMING").is_some(),
            timings: Mutex::new(Vec::new()),
        }
    }
}

// One session per Pipeline. A shared path and file timestamp are not a job identity.
fn begin_session(cfg: &Config) -> Option<Arc<Session>> {
    let modified = cfg.project.metadata().ok()?.modified().ok()?;
    Some(track_session(&cfg.sessions, modified, snapshot(cfg)?))
}

fn track_session(active: &Mutex<Vec<Weak<Session>>>, modified: std::time::SystemTime, contents: Vec<u8>) -> Arc<Session> {
    let session = Arc::new(Session::new(modified, contents));
    let mut sessions = active.lock().unwrap_or_else(PoisonError::into_inner);
    sessions.retain(|s| s.strong_count() > 0);
    sessions.push(Arc::downgrade(&session));
    session
}

pub(super) fn renderers(count: usize) -> Vec<Box<dyn filmcraft_export::FrameRenderer>> {
    let (Some(cfg), Some(window)) = (CONFIG.get(), super::WINDOW_EXPORT.get()) else { return Vec::new() };
    let Some(session) = begin_session(cfg) else { return Vec::new() };
    std::iter::from_fn(|| {
        let renderer = attach(window.renderer()?, cfg, session.clone());
        Some(Box::new(super::GpuFrameRenderer(
            renderer,
            #[cfg(windows)]
            super::ExportPool::window(),
        )) as Box<dyn filmcraft_export::FrameRenderer>)
    })
    .take(count)
    .collect()
}

fn attach(mut renderer: filmcraft_gpu::ExportRenderer, cfg: &'static Config, session: Arc<Session>) -> filmcraft_gpu::ExportRenderer {
    // A resident renderer produces its own complete picture. The separate
    // parameter evaluator still operates on a copy of the host video.
    let resident = cfg.host.worker.is_none();
    let foreground = resident && std::env::var("FILMCRAFT_LINK_VIDEO_ROUNDTRIP").as_deref() != Ok("1");
    renderer.set_linear_filter(move |compositor, plan, tick| {
        let started = std::time::Instant::now();
        if filmcraft_export::render_cancelled() {
            return Err("linked export cancelled".into());
        }
        if session.lanes.retired() {
            return Err("linked session retired".into());
        }
        let mut frame = compositor.prepare_linked_frame(plan).ok_or("cannot prepare the linked frame")?;
        let prepare = started.elapsed().as_nanos() as u64;
        let check = || {
            if filmcraft_export::render_cancelled() {
                return Err("linked export cancelled".to_string());
            }
            if session.lanes.retired() {
                return Err("linked session retired".to_string());
            }
            if !cfg.project.metadata().is_ok_and(|m| m.is_file() && m.len() == session.contents.len() as u64 && m.modified().ok() == Some(session.modified)) {
                session.lanes.retire();
                return Err("linked composition changed during export".to_string());
            }
            Ok(())
        };
        let clients = session
            .clients
            .get_or_init(|| {
                // Subsequent frames check at checkout and after composition.
                // Only opening a client needs this additional filesystem read.
                check()?;
                let started = std::time::Instant::now();
                let double = match std::env::var("FILMCRAFT_LINK_SLOTS").as_deref() {
                    Ok("1") => false,
                    Ok("2") => true,
                    _ => resident,
                };
                let cancelled = || filmcraft_export::render_cancelled() || session.lanes.retired();
                // Keep the shared worker as the control. A second renderer
                // owns another scene and is subject to separate admission.
                let parallel = foreground && double && std::env::var("FILMCRAFT_LINK_RENDERERS").as_deref() == Ok("2");
                let operation = if parallel {
                    Operation::ParallelForeground
                } else if foreground {
                    Operation::Foreground { double }
                } else {
                    Operation::Export { double }
                };
                let clients = cfg.host.open(&cfg.project, operation, Some(session.contents.clone()), &cancelled).map_err(OpenError::message)?;
                if clients.is_empty() || snapshot(cfg).as_deref() != Some(session.contents.as_ref()) {
                    return Err("linked project changed at startup".into());
                }
                filmcraft_gpu::export_renderer::timing::linked_start(started.elapsed());
                session.lanes.register(clients.len());
                Ok(clients.into_iter().map(Mutex::new).collect())
            })
            .as_ref()
            .map_err(|e| {
                session.lanes.retire();
                e.clone()
            })?;
        let asked = std::time::Instant::now();
        // Finish any nested parallel planning before holding a lane. The
        // remaining work submits GPU commands and waits for this client only.
        let mut lease = session.lanes.acquire()?;
        let lane = lease.index;
        let mut client = clients.get(lane).ok_or("unknown linked lane")?.lock().map_err(|_| "linked session interrupted")?;
        let wait = asked.elapsed().as_nanos() as u64;
        check()?;
        let published = std::time::Instant::now();
        if foreground {
            client.begin_foreground_export(tick.0, 1, frame.size()).map_err(|e| e.to_string())?;
        } else {
            client.begin(tick.0, 1, &mut |output| frame.publish(output)).map_err(|e| e.to_string())?;
        }
        let publish = published.elapsed().as_nanos() as u64;
        let mut composed = false;
        let (reply, submit) = client
            .finish_cancellable(
                &|| filmcraft_export::render_cancelled() || session.lanes.retired(),
                Box::new(|src| {
                    composed = if foreground { frame.overlay(src) } else { frame.replace(src) };
                }),
            )
            .map_err(|e| e.to_string())?;
        let t = client.last_transfers();
        drop(client);
        let result = if composed { check() } else { Err("invalid linked output".into()) };
        // Statistics and optional diagnostics do not own any GPU resources.
        // Let the next frame begin immediately after the validated handoff.
        lease.completed = result.is_ok();
        drop(lease);
        filmcraft_gpu::export_renderer::timing::linked_image(
            t.ipc_image_bytes,
            t.host_upload_bytes,
            t.renderer_readback_bytes,
            t.renderer_upload_bytes,
            t.renderer_gpu_frames,
            t.renderer_cpu_frames,
            t.frame_cache_hits,
        );
        if session.diagnostics
            && let Ok(mut timings) = session.timings.lock()
            && timings.len() < 8192
        {
            timings.push(Sample { lane, tick: tick.0, reply: reply.as_nanos() as u64, submit: submit.as_nanos() as u64, prepare, wait, publish });
        }
        result
    });
    renderer
}

#[cfg(test)]
mod tests {
    use super::Lanes;

    #[test]
    fn cancelled_lease_retires_only_its_export_even_with_identical_snapshots() {
        let active = Default::default();
        let start = || super::track_session(&active, std::time::SystemTime::UNIX_EPOCH, vec![1, 2]);
        let a = start();
        let sibling = a.clone();
        let b = start();
        a.lanes.register(1);
        b.lanes.register(1);
        drop(a.lanes.acquire().unwrap());
        assert!(sibling.lanes.acquire().is_err());
        let mut next = b.lanes.acquire().unwrap();
        next.completed = true;
        drop(next);
        assert!(!b.lanes.retired());
    }

    #[test]
    fn faster_lane_can_take_the_next_frame_while_its_peer_is_busy() {
        let lanes = Lanes::default();
        lanes.register(2);
        let mut slow = lanes.acquire().unwrap();
        let mut fast = lanes.acquire().unwrap();
        let first = fast.index;
        assert_ne!(slow.index, first);
        fast.completed = true;
        drop(fast);
        let mut next = lanes.acquire().unwrap();
        assert_eq!(next.index, first);
        next.completed = true;
        slow.completed = true;
    }

    #[test]
    fn cancelled_waiter_leaves_the_busy_lane_with_its_owner() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let lanes = Lanes::default();
        lanes.register(1);
        let mut busy = lanes.acquire().unwrap();
        let cancelled = AtomicBool::new(false);
        let (entered, waiting) = std::sync::mpsc::sync_channel(1);
        let (done, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let stopped = lanes.acquire_cancellable(|| {
                    let flag = cancelled.load(Ordering::Acquire);
                    let _ = entered.try_send(());
                    flag
                });
                done.send(stopped.is_err()).unwrap();
            });
            let entered = waiting.recv_timeout(std::time::Duration::from_secs(5));
            cancelled.store(true, Ordering::Release);
            let stopped = result.recv_timeout(std::time::Duration::from_secs(5));
            // Release before asserting so a regression cannot strand the thread.
            busy.completed = true;
            drop(busy);
            assert!(entered.is_ok());
            assert_eq!(stopped, Ok(true));
        });
        assert!(lanes.acquire().is_ok());
    }

    #[test]
    fn interrupted_frame_retires_waiters_and_late_completions() {
        let lanes = Lanes::default();
        lanes.register(2);
        let interrupted = lanes.acquire().unwrap();
        let mut other = lanes.acquire().unwrap();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| lanes.acquire().is_err());
            drop(interrupted);
            assert!(waiter.join().unwrap());
        });
        other.completed = true;
        drop(other);
        assert!(lanes.acquire().is_err());
    }
}
