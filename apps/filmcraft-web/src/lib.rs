//! FilmCraft in the browser.
//!
//! The same engine and egui UI as the desktop app, compiled to `wasm32-unknown-unknown` and run
//! by eframe's web runner on WebGPU (WebGL2 fallback). What the desktop shell gets from the OS,
//! this crate gets from the browser:
//!
//! | Desktop | Web (`module`) |
//! |---|---|
//! | file system (`filmcraft_engine::FsServices`) | virtual file table of `File`/`Blob`s with chunked range reads, downloads (`fs`) |
//! | file dialogs (rfd) | `<input type=file>` / File System Access pickers, drag-and-drop (`import`) |
//! | auto-save + recovery journal (data dir) | OPFS snapshot + media copies (`recovery`, `opfs`) |
//! | cpal audio output | WebAudio `AudioWorklet`, played-frame clock (`audio`) |
//! | VideoToolbox… | WebCodecs `VideoDecoder` (`webcodecs`) |
//! | frame worker threads | cooperative frame queue pumped between UI frames (`FrameServer::pump`) |
//! | TCP control channel / MCP | `window.filmcraft` JavaScript API (`api`) |
//!
//! Everything here is `wasm32`-only; on other targets the crate is empty.
#![cfg(target_arch = "wasm32")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod api;
pub mod audio;
pub mod diag;
pub mod fonts;
pub mod fs;
pub mod host;
pub mod hostmode;
pub mod import;
pub mod names;
pub mod opfs;
pub mod recovery;
pub mod webcodecs;

use std::cell::RefCell;
use std::sync::Arc;

use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;
use wasm_bindgen::prelude::*;

/// Work for the UI thread with access to the app (posted by async tasks and the JS API).
pub type Action = Box<dyn FnOnce(&mut WebApp, &egui::Context)>;

thread_local! {
    static ACTIONS: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
    static CTX: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
    static INFO: RefCell<serde_json::Value> = const { RefCell::new(serde_json::Value::Null) };
    /// The folder the app's files (the glue, the wasm and the font files) are in, when `start` was
    /// given one: a host page that loads the glue from its own document has a different folder.
    static ASSET_BASE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The URL of the app's font file `name`: beside the app's files (`start`'s asset base, with a
/// trailing `/`), or relative to the page when no base was given (the standalone page).
pub(crate) fn asset_url(name: &str) -> String {
    ASSET_BASE.with(|base| match base.borrow().as_deref() {
        Some(base) => format!("{base}{name}"),
        None => name.to_owned(),
    })
}

/// Run `f` on the UI thread at the next frame.
pub fn post(f: impl FnOnce(&mut WebApp, &egui::Context) + 'static) {
    ACTIONS.with(|a| a.borrow_mut().push(Box::new(f)));
    repaint();
}

/// Ask for a UI frame.
pub fn repaint() {
    CTX.with(|c| {
        if let Some(c) = c.borrow().as_ref() {
            c.request_repaint();
        }
    });
}

/// Give a host that builds its own [`WebApp`] the egui context that [`post`] and [`repaint`] wake.
/// [`start`] calls it; an embedding app that runs `WebApp` in its own eframe runner calls it once
/// from its app creator, or posted actions and JS API requests wait for the next input event.
pub fn set_context(ctx: egui::Context) {
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
}

/// Environment facts reported by `filmcraft.info()` (backend, isolation, codecs…).
pub fn set_info(key: &str, v: serde_json::Value) {
    INFO.with(|i| {
        let mut i = i.borrow_mut();
        if !i.is_object() {
            *i = json!({});
        }
        i[key] = v;
    });
}

pub fn info() -> serde_json::Value {
    INFO.with(|i| i.borrow().clone())
}

/// The eframe app: the shared FilmCraft UI plus the web host's per-frame duties.
pub struct WebApp {
    pub app: FilmcraftApp,
    pub audio: Option<audio::Handle>,
    pub autosave: recovery::Autosave,
    /// The host bridge in host mode (`?host=parent` / `data-host="page"`): written files go to
    /// the host instead of downloads, it hears about unsaved changes, and it opens the files it
    /// sends.
    pub host: Option<host::Bridge>,
    /// Writes waiting for delivery through the browser file service.
    pub saves: host::Saves,
    /// Browser picks and window drops waiting to be imported.
    pub intake: craft::platform::open::FileIntake,
}

impl eframe::App for WebApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, raw_input);
    }

    /// Hidden logic pass for actions, jobs, saves, audio and recovery.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let actions = ACTIONS.with(|a| std::mem::take(&mut *a.borrow_mut()));
        for f in actions {
            // An action may open another project, under the same file name even: what was saved
            // before it goes out first, while the saved bytes and the project's path are still there.
            self.saves.flush(ctx, &self.app.session);
            f(self, ctx);
        }
        self.app.logic_inner(ctx);
        for event in self.intake.take() {
            if let craft::platform::open::Intake::Dropped { files, .. } = event {
                import::take_dropped(&mut self.app, files);
            }
        }
        // exports advance between frames (no threads)
        if self.app.session.pump_jobs(std::time::Duration::from_millis(30)) {
            ctx.request_repaint();
        }
        // In host mode: files written this frame (commands, exports) go to the host, and it
        // hears when unsaved changes appear or go away.
        self.saves.flush(ctx, &self.app.session);
        if let Some(host) = &self.host {
            host.sync(&self.app.session);
        }
        if let Some(a) = &self.audio {
            a.pump();
        }
        self.autosave.tick(&self.app.session, ctx);
        filmcraft_ui_egui::framework::close_path(ctx, &mut self.app);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
    }
}

fn query_flag(name: &str) -> bool {
    web_sys::window().and_then(|w| w.location().search().ok()).and_then(|s| web_sys::UrlSearchParams::new_with_str(&s).ok()).is_some_and(|p| p.has(name))
}

/// The Simplified Chinese face, served beside the wasm as a static file (`xtask web` copies it
/// from craft-fonts). It is not in the wasm binary and not in `fonts/ui/`, so it is fetched only
/// when Chinese is chosen.
const WEB_CHINESE_FONT: &str = "filmcraft-cjk-sc.otf";

/// Fetch the Chinese face for request `id` and hand the bytes (or the failure) back to the app.
/// The app ignores the answer when a later choice superseded the request.
fn request_language_font(language: &str, request_id: u64) {
    if language != "zh-cn" {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let fetched = async {
            let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
            let response: web_sys::Response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(&asset_url(WEB_CHINESE_FONT))).await?.dyn_into()?;
            if !response.ok() {
                return Err(JsValue::from_str("font download failed"));
            }
            let buffer = wasm_bindgen_futures::JsFuture::from(response.array_buffer()?).await?;
            let bytes = js_sys::Uint8Array::new(&buffer);
            if bytes.length() as usize > filmcraft_ui_egui::appearance::MAX_WEB_FONT_BYTES {
                return Err(JsValue::from_str("font is too large"));
            }
            Ok::<Vec<u8>, JsValue>(bytes.to_vec())
        }
        .await;
        post(move |web, ctx| {
            if let Err(error) = &fetched {
                log::warn!("language font {WEB_CHINESE_FONT}: {error:?}");
            }
            web.app.complete_web_font(ctx, request_id, fetched.map_err(|e| format!("{e:?}")));
        });
    });
}

/// Entry point (called by the page's bootstrap script once the wasm module is instantiated).
///
/// `asset_base` is the URL of the folder the app's files are in (`new URL("./", import.meta.url)`
/// from the module that imports the glue). A host page that runs the app in its own document needs
/// it, because the font files are fetched from there and not from the host's page. Omitted, the
/// font files are fetched relative to the page, as the standalone page does.
#[wasm_bindgen]
pub async fn start(canvas_id: String, asset_base: Option<String>) -> Result<(), JsValue> {
    ASSET_BASE.with(|base| *base.borrow_mut() = asset_base.map(|b| if b.ends_with('/') { b } else { format!("{b}/") }));
    eframe::WebLogger::init(log::LevelFilter::Info).ok();
    let t0 = web_time::Instant::now();
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let canvas: web_sys::HtmlCanvasElement = doc.get_element_by_id(&canvas_id).ok_or("no canvas")?.dyn_into()?;

    // Host modes (`craft-web-host`): `?host=parent`, a same-origin page framing FilmCraft in an
    // `<iframe>`, opens files in it and stores what it saves (`host`); unframed there is no parent,
    // so that URL on its own stays the normal app with downloads. `data-host="page"` on the canvas
    // opts a page in instead: it runs FilmCraft in its own document and talks over DOM
    // `CustomEvent`s on the canvas. In host mode the host sends the document to edit, so no demo
    // project opens and nothing from an earlier visit is recovered.
    let host = host::Bridge::connect(&canvas);
    let in_host_mode = host.is_some();

    let isolated = js_sys::Reflect::get(&js_sys::global(), &"crossOriginIsolated".into()).ok().and_then(|v| v.as_bool()).unwrap_or(false);
    // Frame rendering runs cooperatively on this thread. wasm threads need a cross-origin
    // isolated page *and* a build with atomics (nightly `build-std`); this build has none.
    set_info("crossOriginIsolated", json!(isolated));
    set_info("threads", json!(false));
    set_info("frameWorkers", json!("cooperative"));
    set_info("opfs", json!(opfs::available()));

    // Media kept in OPFS by earlier sessions come back under their paths (recovery).
    let restored = if !in_host_mode && opfs::available() && !query_flag("fresh") { recovery::restore_media().await } else { 0 };
    let recovered = if in_host_mode || query_flag("fresh") || query_flag("norecover") { None } else { recovery::load_snapshot().await };
    webcodecs::probe().await;

    api::install()?;
    filmcraft_ui_egui::framework::start_font_catalog(craft::font_catalog::app::AppFonts::default());

    let demo = !in_host_mode && !query_flag("empty");
    let mut web_options = eframe::WebOptions::default();
    // `?webgl`: WebGL2 only. The page reloads with it when starting on WebGPU fails (an adapter
    // whose device can't be created, a driver the browser rejects…); see `index.html`.
    if query_flag("webgl")
        && let eframe::egui_wgpu::WgpuSetup::CreateNew(c) = &mut web_options.wgpu_options.wgpu_setup
    {
        c.instance_descriptor.backends = eframe::wgpu::Backends::GL;
    }
    let runner = eframe::WebRunner::new();
    let host_for_app = host.clone();
    let started = runner
        .start(
            canvas,
            web_options,
            Box::new(move |cc| {
                let wake = cc.egui_ctx.clone();
                let files = craft::platform::browser_files::BrowserFiles::new(move || wake.request_repaint()).page_saves(craft::web_host::files::page_save);
                let pass = cc.egui_ctx.clone();
                let copy = cc.egui_ctx.clone();
                let clipboard = craft::platform::clipboard::EventClipboard::new(
                    move || pass.cumulative_pass_nr(),
                    move |flavors| {
                        for (index, flavor) in flavors.iter().enumerate() {
                            if flavor.mime == craft::platform::clipboard::TEXT
                                && let Ok(text) = std::str::from_utf8(&flavor.data)
                            {
                                copy.copy_text(text.to_owned());
                                return Ok(index);
                            }
                        }
                        Err(craft::platform::clipboard::ClipboardError::NoFormat)
                    },
                );
                let services =
                    filmcraft_ui_egui::framework::HostServices { files: Arc::new(files), clipboard: craft::platform::clipboard::Clipboard::new(clipboard) };
                filmcraft_ui_egui::framework::install_web(&cc.egui_ctx, services);
                set_context(cc.egui_ctx.clone());
                let ctx = cc.egui_ctx.clone();
                let data_wake = ctx.clone();
                fs::set_on_data(move || data_wake.request_repaint());
                // Host mode: written files (saved projects, exports, …) are handed to the host
                // instead of downloading, and it opens the files it sends. Otherwise the app
                // offers what it writes as a browser download.
                let saves = host_for_app.as_ref().map(host::Bridge::saves).unwrap_or_default();
                saves.install();
                if let Some(bridge) = &host_for_app {
                    bridge.install();
                }
                webcodecs::install();
                fonts::install_document_font_hook(ctx.clone());
                let mut session = Session::new(Arc::new(fs::WebServices));
                let mut toast = None;
                // a recovered project whose open waits for media still loading, opened once it has
                let mut recover_later = None;
                if let Some((name, bytes)) = recovered {
                    let path = format!("/recovered/{name}");
                    fs::put(&path, bytes);
                    let _ = filmcraft_media::pending::take();
                    match session.execute("file.open", json!({"path": path})) {
                        Ok(_) => {
                            // the recovered changes are unsaved
                            session.saved_revision = 0;
                            toast = Some(format!("Recovered unsaved changes to {name}"));
                        }
                        Err(_) if filmcraft_media::pending::take() => recover_later = Some((path, name)),
                        Err(e) => log::warn!("recovery failed: {e}"),
                    }
                } else if demo {
                    let _ = session.execute("file.openDemoProject", json!({}));
                }
                let mut app = FilmcraftApp::new(session, &ctx)
                    .with_font_source(filmcraft_ui_egui::appearance::FontSource::default().with_fetcher(Arc::new(fonts::BrowserFetcher)));
                app.hooks.request_language_font = Some(Box::new(request_language_font));
                let wake = ctx.clone();
                let (intake, sender) = craft::platform::open::FileIntake::new(craft::host::Wake::new(move || wake.request_repaint()));
                let (tx, rx) = std::sync::mpsc::channel();
                api::set_sender(tx);
                app = app.with_intake(sender).with_control(rx);
                if let Some(t) = toast {
                    app.status(t);
                }
                if let Some((path, name)) = recover_later {
                    wasm_bindgen_futures::spawn_local(async move {
                        match import::open_project_path(path).await {
                            Ok(_) => crate::post(move |w, _| {
                                // the recovered changes are unsaved
                                w.app.session.saved_revision = 0;
                                w.app.status(format!("Recovered unsaved changes to {name}"));
                            }),
                            Err(e) => log::warn!("recovery failed: {e}"),
                        }
                    });
                }
                let backend = cc.wgpu_render_state.as_ref().map(|rs| rs.adapter.get_info().backend);
                set_info("backend", json!(backend.map(|b| format!("{b:?}"))));
                // The GPU compositor needs float render targets everywhere: WebGPU only (WebGL2
                // composites on the CPU).
                if let Some(rs) = cc.wgpu_render_state.clone()
                    && backend == Some(eframe::wgpu::Backend::BrowserWebGpu)
                    && !query_flag("cpu")
                {
                    app.set_wgpu(rs);
                    set_info("compositor", json!("gpu"));
                } else {
                    set_info("compositor", json!("cpu"));
                }
                let audio = audio::Handle::new();
                if let Some(a) = &audio {
                    app.audio = Some(Box::new(a.clone()));
                }
                set_info("audio", json!(audio.is_some()));
                set_info("restoredMedia", json!(restored));
                Ok(Box::new(WebApp { app, audio, autosave: recovery::Autosave::default(), host: host_for_app, saves, intake }))
            }),
        )
        .await;
    // Ready only once the runner is up: starting can still fail after the app is made.
    if let Some(bridge) = &host {
        match &started {
            Ok(()) => bridge.post_ready(),
            Err(e) => bridge.post_failed(&e.as_string().unwrap_or_else(|| format!("{e:?}"))),
        }
    }
    started?;
    set_info("startupMs", json!(t0.elapsed().as_secs_f64() * 1000.0));
    // keep the runner alive for the page's lifetime
    std::mem::forget(runner);
    if let Some(el) = doc.get_element_by_id("loading") {
        el.remove();
    }
    Ok(())
}
