//! Robustness: a panic while decoding/rendering a frame must not kill the frame worker (the
//! monitors would stay blank), and a panic in the UI pass must not close the app (losing unsaved
//! work) — it shows an error window and the session carries on.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::{FsServices, Services};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::frames::FrameServer;
use serde_json::{Value, json};
#[path = "it/support.rs"]
mod support;
use support::{Drive, builder, demo_session, driver, launch, start};

/// The tests run one at a time: the panic hook is process-wide, so the hook one test installs
/// must not be replaced under another's fault.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Services whose first `faults` reads of media panic, as a decoder hitting a bug would; after
/// that every read goes to the file system.
struct PanicsOnRead {
    faults: AtomicU32,
    files: FsServices,
}

impl PanicsOnRead {
    fn fault(&self) {
        if self.faults.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            panic!("injected decode fault");
        }
    }
}

impl Services for PanicsOnRead {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.fault();
        self.files.read_file(path)
    }

    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        self.fault();
        self.files.read_file_bounded(path, max)
    }

    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.write_file(path, data)
    }

    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.files.file_size(path)
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        self.fault();
        self.files.read_range(path, offset, len)
    }

    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        self.fault();
        self.files.reader(path)
    }

    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        self.files.file_loader()
    }
}

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        craft::platform::logs::crash::install("FilmCraft", env!("CARGO_PKG_VERSION"), None);
        let (harness, tx) = launch(demo_session(), builder());
        start(Driver { harness, tx })
    }

    fn frame_stats(&mut self) -> Value {
        self.ok("ui.menu.invoke", json!({"id": "perf.stats"}))["frames"].clone()
    }

    /// Drain queued requests; running jobs can still finish after this returns.
    fn settle(&mut self) {
        for _ in 0..400 {
            self.frames(1);
            if self.harness.state().frames.queue_len() == 0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                self.frames(1);
                if self.harness.state().frames.queue_len() == 0 {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[test]
fn frame_worker_survives_a_panicking_job_and_keeps_rendering() {
    let _serial = serial();
    let mut d = Driver::demo();
    // The demo's footage is generated, never read from a file: the faults need a clip whose
    // media is a file, so a still is imported and placed alone in a sequence of its own.
    let dir = tempfile::tempdir().expect("a folder for the still");
    let still = dir.path().join("still.png");
    image::RgbaImage::from_pixel(32, 18, image::Rgba([200, 40, 40, 255])).save(&still).expect("the still is written");
    let session = &mut d.harness.state_mut().session;
    let imported = session.execute("file.import", json!({"paths": [still.to_string_lossy()]})).expect("the still imports");
    let item = imported["items"][0].as_u64().expect("the imported item");
    session.execute("file.newSequence", json!({"name": "Still", "video": 1, "audio": 0})).expect("a sequence for the still");
    session.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0.0})).expect("the still is placed");
    let length = session.active_sequence().expect("the still's sequence").duration();
    let length = length.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    assert!(length > 0.0, "the still covers some time");
    d.settle();
    // a frame server of its own over a pool that has opened nothing, so the first reads of the
    // still are the decodes that panic; the session shares that pool, or the app would replace
    // the server as it does after a project opens
    let workers = 2usize;
    let faults = workers + 2;
    let services = Arc::new(PanicsOnRead { faults: AtomicU32::new(faults as u32), files: FsServices });
    let previews = d.harness.state().session.previews.clone();
    let pool = Arc::new(filmcraft_engine::media_pool::MediaPool::default());
    d.harness.state_mut().session.media = pool.clone();
    d.harness.state_mut().frames = Arc::new(FrameServer::new(pool, services.clone(), previews, workers));
    let jobs = |st: &Value| st["jobs"].as_u64().unwrap_or(0);
    // Each new position needs a frame not rendered yet: the first jobs take the faults, later
    // ones must render. `settle` waits for the queue, not for running jobs, so up to one job per
    // worker may still finish after the last panic having started before it: more than `workers`
    // finished jobs after that point include one that started after it. How many jobs a run of
    // positions makes depends on timing (a slow machine merges requests), so the positions go on
    // until that has happened.
    let mut st = d.frame_stats();
    let mut at_last_fault = None;
    let started = std::time::Instant::now();
    for k in 10..=100 {
        if at_last_fault.is_none() && services.faults.load(Ordering::SeqCst) == 0 && st["failedJobs"].as_u64().is_some_and(|failed| failed > 0) {
            at_last_fault = Some(jobs(&st));
        }
        let recovered = at_last_fault.is_some_and(|n| jobs(&st) > n + workers as u64);
        if recovered && d.harness.state().frames.queue_len() == 0 {
            break;
        }
        if started.elapsed() >= std::time::Duration::from_secs(120) {
            break;
        }
        // A nonempty queue can mean busy workers. Keep waiting for their results rather than
        // treating it as worker death. Once recovery is proven, stop adding work and drain it.
        if !recovered {
            d.ok("engine.execute", json!({"command": "playhead.set", "params": {"seconds": length * f64::from(k) / 101.0}}));
        }
        d.settle();
        st = d.frame_stats();
    }
    assert!(st["failedJobs"].as_u64().is_some_and(|failed| failed > 0), "the faults reached the workers: {st}");
    let at_last_fault = at_last_fault.unwrap_or(u64::MAX);
    assert!(jobs(&st) > at_last_fault.saturating_add(workers as u64), "workers still finish jobs after the panics (from {at_last_fault}): {st}");
    assert_eq!(d.harness.state().frames.queue_len(), 0, "no job stuck in the queue");
}

/// The error `Prompt` is a dialog named by its title; its heading carries the same name.
fn prompt_listed(d: &Driver) -> bool {
    d.harness.query_all_by_label("FilmCraft hit an error").any(|node| node.accesskit_node().role() == egui::accesskit::Role::Dialog)
}

#[test]
fn a_ui_panic_shows_an_error_window_and_the_app_keeps_running() {
    let _serial = serial();
    let mut d = Driver::demo();
    d.harness.state_mut().panic_next_frame = true;
    d.frames(2);
    assert!(d.harness.state().ui_error.is_some(), "the fault was recorded");
    let shown = d.harness.state().ui_error.clone().unwrap_or_default();
    assert!(shown.contains("injected UI fault"), "the error window shows the panic's own message, not a generic one: {shown}");
    // the session survived: commands still run and the error prompt is on screen
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"seconds": 2.0}}));
    assert!(prompt_listed(&d), "the prompt is listed");
    // the prompt is drawn from `ui_error`, not listed on the window's dialog host: answer its Continue
    d.harness.query_all_by_label("Continue").find(|node| node.accesskit_node().role() == egui::accesskit::Role::Button).expect("the prompt's Continue").click();
    d.frames(3);
    assert!(d.harness.state().ui_error.is_none(), "Continue clears the error");
    assert!(!prompt_listed(&d), "and the prompt is gone");
    // and the UI keeps drawing normally afterwards
    let els = d.ok("ui.elements", json!({"prefix": "timeline."}));
    assert!(els.as_array().is_some_and(|a| !a.is_empty()) || els.is_object(), "{els}");
}

/// Tiny windows and squeezed panels: dock splits under 40 points used to panic in
/// `dock::layout` (`clamp` with min > max), killing the app (web) or the UI pass.
#[test]
fn tiny_windows_and_squeezed_panels_do_not_panic() {
    let _serial = serial();
    craft::platform::logs::crash::install("FilmCraft", env!("CARGO_PKG_VERSION"), None);
    for (w, h) in [(120.0, 80.0), (300.0, 200.0), (60.0, 40.0), (900.0, 560.0)] {
        let session = demo_session();
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let mut harness = Harness::builder().with_size(egui::vec2(w, h)).with_max_steps(10_000).build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        for ws in ["Editing", "Color", "Audio", "Effects", "Captions and Graphics", "Assembly"] {
            harness.state_mut().set_workspace(ws);
            for _ in 0..3 {
                harness.step();
            }
        }
        assert!(harness.state().ui_error.is_none(), "{w}x{h}: {:?}", harness.state().ui_error);
    }
}
