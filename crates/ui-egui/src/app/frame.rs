use craft::behavior::IconId;
use craft::ui::bars::{Bar, BarBackgroundPress, BarKind, StatusMessage, StatusProgress};
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, BodyCx, Props as _, Show as _, ShowContainer as _, clicked};
use craft::ui::dialog::Prompt;
use craft::ui::display::{Progress, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::notices::NoticeCenter;
use craft::ui::popover::DropVeil;
use craft::ui::runtime::env::WindowKey;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::shell::{AppShell, ScreenMode};
use craft::ui::style::TypeRole;

use super::{FilmcraftApp, Tick, header, panels, state, updates_ui};
use crate::i18n::{I18N, lang};

impl FilmcraftApp {
    // ---------------------------------------------------------------- frame

    /// Settings ▸ Media ▸ Automatically refresh growing files: every *Refresh growing files every*
    /// seconds, and as soon as the window comes back to the front (after a render in another app),
    /// stamp the project's media files on a worker thread and read the changed ones again
    /// ([`filmcraft_engine::media_watch`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn tick_media_refresh(&mut self, ctx: &egui::Context, now: f64) {
        if let Some(r) = self.session.poll_media_scan() {
            match r {
                Ok(r) => {
                    if let Some(n) = r["refreshed"].as_array().map(Vec::len).filter(|n| *n > 0) {
                        self.status(format!("Refreshed {n} media item(s) changed on disk"));
                    }
                }
                Err(e) => self.status(e.to_string()),
            }
        }
        let media = &self.session.prefs.media;
        let (on, every) = (media.refresh_growing_files, f64::from(media.growing_refresh_seconds.max(1)));
        let (last_key, focus_key) = (egui::Id::unique("mediaWatch.lastScan"), egui::Id::unique("mediaWatch.focused"));
        let focused = self.native_window_focused.unwrap_or(false);
        let was_focused: bool = ctx.data(|d| d.get_temp(focus_key)).unwrap_or(focused);
        ctx.data_mut(|d| d.insert_temp(focus_key, focused));
        if !on || !filmcraft_engine::media_watch::has_media_files(&self.session.project) {
            return;
        }
        let last: f64 = ctx.data(|d| d.get_temp(last_key)).unwrap_or(f64::NEG_INFINITY);
        if now - last >= every || (focused && !was_focused) {
            ctx.data_mut(|d| d.insert_temp(last_key, now));
            self.session.start_media_scan();
        }
        let wait = if self.session.media_scan.is_some() { 0.1 } else { (every - (now - last)).clamp(0.1, every) };
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
    }

    /// The document's title: the held title of a capture first, else the project name, marked
    /// "Edited" while it has unsaved changes. The header and the window title show the same text.
    pub fn document_title(&self) -> String {
        if let Some(title) = &self.holds.title_override {
            return title.clone();
        }
        // With no project open the window is the app's (FilmCraft Nightly in the nightly build).
        if !self.project_open() {
            return crate::os_window::name().into();
        }
        if self.session.is_dirty() { tlf!("{name} - Edited", name = self.session.project.name) } else { self.session.project.name.clone() }
    }

    /// Top-level UI pass: honor the injected panic test hook, then lay out the window on one
    /// `AppShell` (header, body by mode, status bar) and show what draws over it.
    pub(super) fn frame(&mut self, ui: &mut egui::Ui) {
        if std::mem::take(&mut self.panic_next_frame) {
            crate::injected_fault("injected UI fault");
        }
        let ctx = ui.ctx().clone();
        self.settle_project_open();
        // Text to Speech panel selection and its repaint cadence are presentation state; they do
        // not poll a background queue.
        panels::tts::follow_selection(self);
        panels::graphics::session::reconcile(self);
        // One request per bring-forward: this pass's dock runs all pass it, and a later pass does
        // not take the stacking back.
        self.dock_focus_pass = self.dock_focus.take();
        self.dock_raise_pass = self.dock_raise.take();
        if self.ui.tts.pending.is_some() || self.ui.tts.download_job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let show_status_bar = self.ui.show_status_bar;
        let hint = if show_status_bar { self.status_text(ui) } else { String::new() };
        let job = self.running_job();
        // asked every frame though shown once a second: each call is also a reading of the job's speed
        let eta = job.as_ref().and_then(|job| job.progress.eta());
        let mut cancel_job = false;
        // the button is for the newest job that has a window, whatever the preference says (#1192)
        let windowed = self.windowed_jobs().next().map(|j| j.id);
        let mut ask_window = false;
        let mut surface_clicked = false;
        let screen = if self.ui.fullscreen_program { ScreenMode::FullScreen } else { ScreenMode::Standard };
        let title = self.document_title();
        let show_header = self.ui.show_header;

        panels::audio_fx_editor::sync(self, &ctx);
        let shown = AppShell::new(WindowKey::main())
            .screen_mode(Bind::given(screen))
            .window_title(title)
            .title_bar_if(show_header, |_: &FilmcraftApp| None, |ui, cx: &mut BodyCx<'_>, app: &mut FilmcraftApp| header::show(app, ui, cx))
            .status(
                show_status_bar,
                |_: &FilmcraftApp| None,
                |ui, _, _: &mut FilmcraftApp| {
                    // A click on the bar beside the message dismisses it, as production did.
                    let bar = Bar::new("", BarKind::Status)
                        .background_press(BarBackgroundPress::Click)
                        .trailing(|ui, _| {
                            let Some(job) = &job else { return };
                            if windowed.is_some() {
                                let tip = tl!("Show a progress window while exporting or rendering").to_string();
                                let shown = IconButton::new(IconId::new("app_window"))
                                    .label(tl!("Show progress window").to_string())
                                    .tooltip(tip)
                                    .automation_key("status.job.window")
                                    .show(ui);
                                ask_window |= clicked(&shown);
                            }
                            let fraction = job.progress.fraction().clamp(0.0, 1.0);
                            let verb = if matches!(job.kind, filmcraft_engine::JobKind::Preview | filmcraft_engine::JobKind::AudioPreview) {
                                I18N.t(lang(), &job.label).to_string()
                            } else if job.label.starts_with("Downloading ") {
                                // a speech model download (G19): it is not an export
                                tl!("Downloading").to_string()
                            } else if let Some(clip) = job.label.strip_prefix("Stabilizing ") {
                                format!("{} {clip}", tl!("Stabilizing"))
                            } else if job.label.starts_with("Transcribe ") {
                                tl!("Transcribing").to_string()
                            } else {
                                tl!("Exporting").to_string()
                            };
                            let progress = StatusProgress::new(format!("{verb}…"), Some(fraction))
                                .remaining(eta)
                                .cancel(tl!("Cancel").to_string())
                                .automation_key("status.job");
                            cancel_job |= progress.show(ui).cancelled;
                        })
                        .show(ui, |ui, _| {
                            StatusMessage::new(hint.clone()).automation_key("status.text").show(ui);
                        });
                    surface_clicked |= bar.output.surface_clicked;
                },
            )
            .body(|ui, _, app: &mut FilmcraftApp| {
                panels::dialogs::windows(app, ui);
                if app.ui.fullscreen_program {
                    // The backdrop and the hidden pointer of `ScreenMode::FullScreen` belong to the framework shell's full-screen mode; the body draws the monitor only.
                    let full = ui.max_rect();
                    panels::monitor::show(app, ui, full, panels::monitor::Which::Program);
                    return;
                }
                let rect = ui.max_rect();
                // The files the OS dropped that no panel's own target took wait for the next
                // input pass (`handle_drops`) with the files of the dock's windows.
                let mut dropped = Vec::new();
                let _ = DropVeil::new(tl!("Import").to_string()).positional().show_with_files(ui, |ui, files| {
                    dropped = files.map(|files| files.files.clone()).unwrap_or_default();
                    match app.ui.mode {
                        state::Mode::Edit => app.dock_area(ui, rect),
                        state::Mode::Home => panels::home::show(app, ui),
                        state::Mode::Import => panels::import_mode::show(app, ui),
                        state::Mode::Export => panels::export_mode::show(app, ui),
                    }
                });
                app.window_files.extend(dropped);
            })
            .show(ui, self);
        self.ui.fullscreen_program = shown.screen_mode == ScreenMode::FullScreen;
        panels::keyboard::apply_pending_monitor_fullscreen(self, &ctx);

        let notices = NoticeCenter::new().show(ui);
        crate::graphics_notice::ends(self, &ctx, &notices.ends);
        crate::notices::ends(self, &ctx, &notices.ends);
        panels::shortcuts::ends(self, &notices.ends);
        panels::dialogs::show(self, &ctx);
        if ask_window && let Some(id) = windowed {
            self.ui.progress_window_asked = Some(id);
            self.ui.progress_window_hidden.retain(|hidden| *hidden != id);
        }
        // drawn whether or not the status bar shows
        self.job_window(ui);
        // after the panels, so a Cancel pressed in this pass wins over a download finishing in it
        panels::speech_model::poll(self, &ctx);
        updates_ui::show(self, ui);

        if cancel_job && let Some(job) = &job {
            // Go through the command so a Warp Stabilizer analysis also sees its stop flag; a bare
            // `progress.cancel` only stops the job once the analysis has already returned.
            let _ = self.session.execute("jobs.cancel", serde_json::json!({"job": job.id}));
            // a render still running under a cancelled export plays when it is done
            if self.watched_render.is_some_and(|w| w.0 == job.id) {
                self.watched_render = None;
            }
        }
        if surface_clicked {
            self.ui.status.clear();
        }
    }

    /// The text of the status bar's message: the status the app set, which clears after eight
    /// seconds, else the control server's startup notice, else the hint of the current tool.
    fn status_text(&mut self, ui: &egui::Ui) -> String {
        let now = ui.input(|i| i.time);
        if self.ui.status != self.status_seen.0 {
            self.status_seen = (self.ui.status.clone(), now);
        } else if !self.ui.status.is_empty() {
            if now - self.status_seen.1 > 8.0 {
                self.ui.status.clear();
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
        }
        // The control server's startup notice (#3436): a session that asked for `--control` must
        // be able to see that it is not serving, whenever it looks. Any real status replaces it;
        // it comes back once that clears. Each cause translates as a whole sentence, so the
        // status bar reads in the interface language throughout.
        if self.ui.status.is_empty()
            && let Some(notice) = &self.control_notice
        {
            match notice {
                crate::ControlNotice::Token => {
                    self.ui.status =
                        tl!("The control server is disabled: FILMCRAFT_CONTROL_TOKEN must contain 64 random hex characters (see docs/control-protocol.md)")
                            .into()
                }
                crate::ControlNotice::Bind { port, error } => {
                    self.ui.status = tlf!("The control server can't listen on 127.0.0.1:{port}: {error}", port = port, error = error)
                }
            }
        }
        if !self.ui.status.is_empty() { self.ui.status.clone() } else { self.hint_text() }
    }

    /// The running job (export / render previews), if any; plays the rendered range when a preview
    /// render completes. Runs every frame, with or without the status bar.
    pub(super) fn poll_jobs(&mut self, ctx: &egui::Context) -> Option<filmcraft_engine::Job> {
        use std::sync::atomic::Ordering;
        let running = self.session.jobs.iter().rev().find(|j| !j.progress.finished.load(Ordering::Relaxed)).cloned();
        // Play after rendering previews.
        if let Some((id, from)) = self.watched_render
            && let Some(j) = self.session.jobs.iter().find(|j| j.id == id)
            && j.progress.finished.load(Ordering::Relaxed)
        {
            self.watched_render = None;
            let ok = j.progress.error.lock().map(|e| e.is_none()).unwrap_or(false);
            if ok && self.ui.play_after_render && !self.playback.playing {
                self.session.set_playhead(from);
                self.play(1.0);
            }
        }
        let job = running?;
        if job.kind == filmcraft_engine::JobKind::Preview && self.watched_render.is_none_or(|w| w.0 != job.id) {
            let from = self.session.active_sequence().and_then(|q| q.mark_in).unwrap_or(Tick::ZERO);
            self.watched_render = Some((job.id, from));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
        Some(job)
    }

    /// The running job for drawing only; polling/play-after-render stays in logic.
    fn running_job(&self) -> Option<filmcraft_engine::Job> {
        use std::sync::atomic::Ordering;
        self.session.jobs.iter().rev().find(|j| !j.progress.finished.load(Ordering::Relaxed)).cloned()
    }

    /// The unfinished jobs the progress window can show: exports and preview renders, not narration,
    /// tracking or proxy jobs.
    fn windowed_jobs(&self) -> impl Iterator<Item = &filmcraft_engine::Job> {
        use filmcraft_engine::JobKind;
        use std::sync::atomic::Ordering;
        self.session.jobs.iter().rev().filter(|j| {
            !j.progress.finished.load(Ordering::Relaxed)
                && matches!(j.kind, JobKind::Export | JobKind::QuickExport | JobKind::Queue | JobKind::Preview | JobKind::AudioPreview)
        })
    }

    /// The running job's progress window while Preferences ▸ General ▸ "Show a progress window while exporting or
    /// rendering" is on, or once the status bar's button asked for it (#1192): what it is doing, the bar with the
    /// counts and percentage, Cancel, and Hide, which closes it for that job only.
    fn job_window(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering;
        let live: Vec<u64> = self.windowed_jobs().map(|j| j.id).collect();
        self.ui.progress_window_hidden.retain(|id| live.contains(id));
        if self.ui.progress_window_asked.is_some_and(|id| !live.contains(&id)) {
            self.ui.progress_window_asked = None;
        }
        // the newest job whose window is wanted: one hidden window leaves an older job's open
        let (always, asked) = (self.session.prefs.general.show_progress_window, self.ui.progress_window_asked);
        let Some(job) = self.windowed_jobs().find(|j| !self.ui.progress_window_hidden.contains(&j.id) && (always || asked == Some(j.id))).cloned() else {
            return;
        };
        let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
        let fraction = job.progress.fraction().clamp(0.0, 1.0);
        // the framework's job progress window, drawn from its `Prompt` so it carries automation ids
        let mut open = true;
        let shown = Prompt::new(tl!("Progress").to_string(), format!("{}…", I18N.t(lang(), &job.label)))
            .extras(|ui| {
                Progress::new(fraction).automation_key("progress.window.bar").show(ui);
                Row::new().show(ui, |ui, _| {
                    if total > 0 {
                        Text::new(format!("{done} / {total}")).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                    }
                    Text::new(format!("{:.0}%", fraction * 100.0)).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                });
            })
            .answers([
                FooterButton::new(tl!("Cancel").to_string(), DialogRole::Cancel).key("cancel"),
                FooterButton::new(tl!("Continue in Background").to_string(), DialogRole::Other).key("hide"),
            ])
            .opened(Bind::bound(&mut open))
            .automation_key("progress.window")
            .show(ui);
        let Some(picked) = shown.picked else { return };
        // Cancel is the first answer, and Escape or the close action give it too
        if picked == 0 {
            if let Err(e) = self.session.execute("jobs.cancel", serde_json::json!({"job": job.id})) {
                self.ui.status = e.to_string();
            }
            // a render still running under the cancelled export plays when it is done
            if self.watched_render.is_some_and(|w| w.0 == job.id) {
                self.watched_render = None;
            }
        }
        self.ui.progress_window_hidden.push(job.id);
        // another running job's request stands: closing this window is about this job only
        if self.ui.progress_window_asked == Some(job.id) {
            self.ui.progress_window_asked = None;
        }
    }

    /// Contextual hint for the status bar (Premiere shows tool/gesture hints here).
    fn hint_text(&self) -> String {
        // Home has no tool: its cards and list say what they do.
        if self.ui.mode == state::Mode::Home {
            return String::new();
        }
        let mac = cfg!(target_os = "macos");
        match self.ui.tool {
            state::Tool::Selection if mac => {
                tl!("Click to select, or click in empty space and drag to marquee select. Use Shift, Opt, and Cmd for other options.")
            }
            state::Tool::Selection => tl!("Click to select, or click in empty space and drag to marquee select. Use Shift, Alt, and Ctrl for other options."),
            state::Tool::TrackSelectForward => tl!("Click to select all clips to the right in all tracks. Shift-click for a single track."),
            state::Tool::TrackSelectBackward => tl!("Click to select all clips to the left in all tracks. Shift-click for a single track."),
            state::Tool::Ripple => tl!("Drag an edit point to ripple trim; later clips move to keep the gap closed."),
            state::Tool::Rolling => tl!("Drag an edit point to roll it: the out of one clip and the in of the next move together."),
            state::Tool::RateStretch => tl!("Drag an edge to change the clip's speed so it fills the new duration."),
            state::Tool::Remix => tl!("Drag the edge of a music clip to remix it to the new duration at musically matching beats."),
            state::Tool::Razor => tl!("Click to split a clip. Shift-click to split all tracks."),
            state::Tool::Slip => tl!("Drag a clip to slip its source in/out without moving it."),
            state::Tool::Slide => tl!("Drag a clip to slide it between its neighbours."),
            state::Tool::Hand => tl!("Drag to scroll the timeline."),
            state::Tool::Zoom if mac => tl!("Click to zoom in; Opt-click to zoom out."),
            state::Tool::Zoom => tl!("Click to zoom in; Alt-click to zoom out."),
            _ => "",
        }
        .to_string()
    }
}

impl FilmcraftApp {
    /// The "FilmCraft hit an error" prompt after a caught UI panic, drawn every pass while the
    /// error is open. Save Project runs `file.save` and leaves the prompt open; Continue, Escape
    /// and the close action clear the error.
    ///
    /// Called by `ui_inner` after the panic guard, so a panel that panics on every pass cannot hide it.
    pub(super) fn error_window(&mut self, ui: &mut egui::Ui) {
        let Some(msg) = self.ui_error.clone() else { return };
        let mut prompt = Prompt::new(
            tl!("FilmCraft hit an error").to_string(),
            tl!("Something went wrong while drawing the window. Your project is still open; save it to be safe.").to_string(),
        )
        .paragraph(msg)
        .automation_key("error")
        .answers([
            FooterButton::new(tl!("Save Project").to_string(), DialogRole::Accept).stays_open(true).key("save").start_place(0),
            FooterButton::new(tl!("Continue").to_string(), DialogRole::Cancel).key("dismiss").start_place(1),
        ]);
        if let Some(path) = craft::platform::logs::crash::log_path() {
            prompt = prompt.note(tlf!("Details: {path}", path = path.display()));
        }
        // Production's error window was one of its small dialogs, not a message box: the bold title centred on its
        // title bar, Save Project then Continue at the start.
        let out = craft::ui::runtime::env::with_env(ui, crate::panels::dialogs::small_window, |ui| prompt.show(ui));
        if out.picked == Some(0) {
            let ctx = ui.ctx().clone();
            let _ = crate::menus::invoke(self, &ctx, "file.save", serde_json::json!({}));
        }
        if out.closed.is_some() {
            self.ui_error = None;
        }
    }
}
