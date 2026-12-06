use super::{FilmcraftApp, Tick, Tokens, crash, header, i18n, panels, state, updates_ui, widgets};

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

    /// Top-level UI pass: set the language, honor the injected panic test hook, lay out header, body and status bar, and dispatch the active mode.
    pub(super) fn frame(&mut self, ui: &mut egui::Ui) {
        i18n::set_current(self.ui.language);
        if std::mem::take(&mut self.panic_next_frame) {
            crash::injected_fault("injected UI fault");
        }
        let ctx = ui.ctx().clone();
        // Text to Speech panel selection and its repaint cadence are presentation state; they do
        // not poll a background queue.
        panels::tts::follow_selection(self);
        if self.ui.tts.pending.is_some() || self.ui.tts.download_job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let t = self.tokens;
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, t.app_bg);
        if self.ui.fullscreen_program {
            ui.painter().rect_filled(full, 0.0, egui::Color32::BLACK);
            panels::monitor::show(self, ui, full, panels::monitor::Which::Program);
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            return;
        }
        let header_h = if self.ui.show_header { header::HEIGHT } else { 0.0 };
        let header = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), header_h));
        if self.ui.show_header {
            header::show(self, ui, header);
        }
        let status_h = if self.ui.show_status_bar { 20.0 } else { 0.0 };
        let body = egui::Rect::from_min_max(egui::pos2(full.min.x + 1.0, header.max.y + 1.0), egui::pos2(full.max.x - 1.0, full.max.y - status_h - 2.0));
        match self.ui.mode {
            state::Mode::Edit => self.dock_area(ui, body),
            state::Mode::Import => panels::import_mode::show(self, ui, body),
            state::Mode::Export => panels::export_mode::show(self, ui, body),
        }
        // the Timeline has had its chance to place a file drop this frame; anything left stays a bin import
        self.pending_timeline_drop = None;
        panels::dialogs::show(self, &ctx);
        panels::file_dialogs::show_overwrite(self, &ctx);
        updates_ui::show(self, ui);
        if !self.ui.show_status_bar {
            // no bar to draw the job in, but the progress window still shows
            self.job_window(ui.ctx());
            return;
        }
        // Status / hint bar
        let sb = egui::Rect::from_min_max(egui::pos2(full.min.x, full.max.y - status_h), full.max);
        ui.painter().rect_filled(sb, 0.0, t.header_bg);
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
        let hint = if !self.ui.status.is_empty() { self.ui.status.clone() } else { self.hint_text() };
        // the bar goes under the text and the job's controls, so they get their own clicks
        let resp = ui.interact(sb, egui::Id::unique("status-bar"), egui::Sense::click());
        if resp.clicked() {
            self.ui.status.clear();
        }
        let right = self.job_status(ui, sb, &t).unwrap_or(sb.max.x);
        // A label, not painted text, so a path or an error can be selected and copied (#2295);
        // too long a message ends in "…" before the job's progress and shows in full on hover.
        let text = egui::Rect::from_min_max(egui::pos2(sb.min.x + 10.0, sb.min.y), egui::pos2((right - 10.0).max(sb.min.x + 10.0), sb.max.y));
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(text).id_salt("status-text").layout(egui::Layout::left_to_right(egui::Align::Center)));
        let shown = row.add(egui::Label::new(egui::RichText::new(&hint).font(Tokens::ui(11.0)).color(t.text_dim)).selectable(true).truncate());
        self.auto.add("status.text", shown.rect, &hint);
        self.job_window(ui.ctx());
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
        if job.label.starts_with("Rendering ") && !job.label.contains("audio") && self.watched_render.is_none_or(|w| w.0 != job.id) {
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
        use std::sync::atomic::Ordering;
        self.session
            .jobs
            .iter()
            .rev()
            .filter(|j| !j.progress.finished.load(Ordering::Relaxed) && (self.session.export_offline.contains_key(&j.id) || j.label.starts_with("Rendering")))
    }

    /// A window with the running job's progress while Preferences ▸ General ▸ "Show a progress window
    /// while exporting or rendering" is on (#1192): what it is doing, a bar with the percentage, how
    /// much of the work is done, the time left, and Cancel. Closing it hides it for that job only.
    /// Automation ids `progress.window`, `.bar`, `.cancel`.
    fn job_window(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        let live: Vec<u64> = self.windowed_jobs().map(|j| j.id).collect();
        self.ui.progress_window_hidden.retain(|id| live.contains(id));
        if self.ui.progress_window_asked.is_some_and(|id| !live.contains(&id)) {
            self.ui.progress_window_asked = None;
        }
        // the newest job whose window is wanted: one closed window leaves an older job's open
        let (always, asked) = (self.session.prefs.general.show_progress_window, self.ui.progress_window_asked);
        let Some(job) = self.windowed_jobs().find(|j| !self.ui.progress_window_hidden.contains(&j.id) && (always || asked == Some(j.id))).cloned() else {
            return;
        };
        let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
        let f = job.progress.fraction().clamp(0.0, 1.0);
        let left = job.progress.eta().map(panels::left_text).unwrap_or_default();
        let verb = crate::i18n::t(&job.label).to_string();
        let mut open = true;
        let mut cancel = false;
        let window = egui::Window::new(tl!("Progress"))
            .id(egui::Id::unique("job-progress-window"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(crate::widgets::dialog_center(ctx))
            .show(ctx, |ui| {
                ui.set_min_width(300.0);
                ui.label(format!("{verb}…"));
                let bar = ui.add(egui::ProgressBar::new(f).text(format!("{:.0}%{left}", f * 100.0)));
                self.auto.add("progress.window.bar", bar.rect, &format!("{:.0}%", f * 100.0));
                if total > 0 {
                    ui.label(egui::RichText::new(format!("{done} / {total}")).weak());
                }
                let button = ui.button(tl!("Cancel"));
                self.auto.add("progress.window.cancel", button.rect, "Cancel");
                cancel = button.clicked();
            });
        if let Some(window) = window {
            self.auto.add("progress.window", window.response.rect, &verb);
        }
        if cancel {
            job.progress.cancel.store(true, Ordering::Relaxed);
            // a render still running under the cancelled export plays when it is done
            if self.watched_render.is_some_and(|w| w.0 == job.id) {
                self.watched_render = None;
            }
        }
        if !open || cancel {
            self.ui.progress_window_hidden.push(job.id);
            self.ui.progress_window_asked = None;
        }
    }

    /// Right side of the status bar: the running job (export / render previews) with a progress
    /// bar and a cancel button. Returns where it starts, if a job is running.
    fn job_status(&mut self, ui: &mut egui::Ui, sb: egui::Rect, t: &Tokens) -> Option<f32> {
        use std::sync::atomic::Ordering;
        let job = self.running_job()?;
        let f = job.progress.fraction().clamp(0.0, 1.0);
        // asked every frame though shown once a second: each call is also a reading of the job's speed
        let eta = job.progress.eta();
        let cancel = egui::Rect::from_center_size(egui::pos2(sb.max.x - 14.0, sb.center().y), egui::vec2(14.0, 14.0));
        let bar = egui::Rect::from_min_size(egui::pos2(cancel.min.x - 128.0, sb.center().y - 3.0), egui::vec2(120.0, 6.0));
        let p = ui.painter();
        p.rect_filled(bar, 3.0, t.separator);
        p.rect_filled(egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * f, bar.height())), 3.0, t.accent);
        let (now, font) = (self.now(), Tokens::ui(11.0));
        let shown = match self.job_text.take().filter(|s| s.job == job.id) {
            Some(s) if (s.at..s.at + panels::JobText::EVERY).contains(&now) => s,
            old => {
                let verb = if job.label.starts_with("Rendering") { crate::i18n::t(&job.label).to_string() } else { tl!("Exporting").to_string() };
                let label = format!("{:.0}%{}", f * 100.0, eta.map(panels::left_text).unwrap_or_default());
                let text = format!("{verb}… {label}");
                // room from the start for 100 % and the longest time shown (99:59:59), so no estimate
                // moves the start of the text
                let room = format!("{verb}… 100%{}", panels::left_text(std::time::Duration::from_secs(100 * 3600 - 1)));
                let width = [&text, &room].map(|s| widgets::tabular_text(p, s, &font, t.text_dim).1).into_iter().fold(old.map_or(0.0, |o| o.width), f32::max);
                panels::JobText { job: job.id, at: now, text, label, width }
            }
        };
        let mut start = bar.min.x - 8.0 - shown.width;
        widgets::paint_tabular(p, egui::pos2(start, sb.center().y), widgets::tabular_text(p, &shown.text, &font, t.text_dim).0, t.text_dim);
        let left = shown.label.clone();
        self.job_text = Some(shown);
        // the bar shows the newest job of any kind; the button is for the newest that has a window
        let windowed = self.windowed_jobs().next().map(|j| j.id);
        if let Some(windowed) = windowed {
            // the progress window, one click away whatever the preference says (#1192): two overlapping
            // frames, left of the percentage
            let window = egui::Rect::from_center_size(egui::pos2(start - 14.0, sb.center().y), egui::vec2(16.0, 16.0));
            start = window.min.x;
            let wresp = ui.interact(window, egui::Id::unique(("job-window", windowed)), egui::Sense::click());
            let wc = if wresp.hovered() || self.ui.progress_window_asked == Some(windowed) { t.hot_text } else { t.text_dim };
            p.rect_stroke(
                egui::Rect::from_min_size(window.min + egui::vec2(1.0, 4.0), egui::vec2(10.0, 8.0)),
                1.0,
                egui::Stroke::new(1.2, wc),
                egui::StrokeKind::Inside,
            );
            p.rect_stroke(
                egui::Rect::from_min_size(window.min + egui::vec2(5.0, 1.0), egui::vec2(10.0, 8.0)),
                1.0,
                egui::Stroke::new(1.2, wc),
                egui::StrokeKind::Inside,
            );
            self.auto.add("status.job.window", window, "Show progress window");
            if wresp.on_hover_text(tl!("Show a progress window while exporting or rendering")).clicked() {
                self.ui.progress_window_asked = Some(windowed);
                self.ui.progress_window_hidden.retain(|id| *id != windowed);
            }
        }
        let resp = ui.interact(cancel, egui::Id::unique(("job-cancel", job.id)), egui::Sense::click());
        let c = if resp.hovered() { t.hot_text } else { t.text_dim };
        let k = 3.5;
        p.line_segment([cancel.center() - egui::vec2(k, k), cancel.center() + egui::vec2(k, k)], egui::Stroke::new(1.4, c));
        p.line_segment([cancel.center() + egui::vec2(-k, k), cancel.center() + egui::vec2(k, -k)], egui::Stroke::new(1.4, c));
        self.auto.add("status.job.cancel", cancel, &format!("Cancel {}", job.label));
        self.auto.add("status.job.progress", bar, &left);
        if resp.on_hover_text(tl!("Cancel")).clicked() {
            job.progress.cancel.store(true, Ordering::Relaxed);
            if self.watched_render.is_some_and(|w| w.0 == job.id) {
                self.watched_render = None;
            }
        }
        Some(start)
    }

    /// Contextual hint for the status bar (Premiere shows tool/gesture hints here).
    fn hint_text(&self) -> String {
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
    /// The "FilmCraft hit an error" window after a caught UI panic. Automation ids:
    /// `error.dismiss`, `error.save`.
    pub(super) fn error_window(&mut self, ctx: &egui::Context) {
        let Some(msg) = self.ui_error.clone() else { return };
        let mut close = false;
        egui::Window::new(tl!("FilmCraft hit an error"))
            .id(egui::Id::unique("FilmCraft hit an error"))
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(crate::widgets::dialog_center(ctx))
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(tl!("Something went wrong while drawing the window. Your project is still open; save it to be safe."));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&msg).monospace().small());
                if let Some(p) = crash::log_path() {
                    ui.label(egui::RichText::new(tlf!("Details: {path}", path = p.display())).small());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let s = ui.button(tl!("Save Project"));
                    self.auto.add("error.save", s.rect, "Save Project");
                    if s.clicked() {
                        let _ = crate::menus::invoke(self, ctx, "file.save", serde_json::json!({}));
                    }
                    let d = ui.button(tl!("Continue"));
                    self.auto.add("error.dismiss", d.rect, "Continue");
                    close |= d.clicked();
                });
            });
        if close {
            self.ui_error = None;
        }
    }
}

#[cfg(test)]
mod job_status_tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::*;

    /// The status bar's export text changed on every frame, and right-aligned against the bar, so
    /// "Exporting… 46%" jumped sideways whenever the time left gained or lost a digit or its hour.
    #[test]
    fn the_job_text_changes_once_a_second_and_where_it_starts_stays_put() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let job = filmcraft_engine::Job { id: 7, label: "Exporting".into(), progress: Default::default(), result: Default::default() };
        let progress = job.progress.clone();
        progress.total.store(1_000_000, Ordering::Relaxed);
        progress.done.store(460_000, Ordering::Relaxed);
        app.session.jobs.push(job);
        let (ctx, t) = (egui::Context::default(), Tokens::for_kind(crate::theme::ThemeKind::Dark));
        let sb = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 24.0));
        let draw = |app: &mut FilmcraftApp, now: f64| {
            app.set_now_for_test(now);
            let mut start = None;
            ctx.run_ui(egui::RawInput::default(), |ui| start = app.job_status(ui, sb, &t)).textures_delta.clear();
            (start, app.job_text.as_ref().map(|s| s.label.clone()))
        };
        // before any estimate
        let (first, label) = draw(&mut app, 8.0);
        assert_eq!(label.as_deref(), Some("46%"));
        // 100 units a second (readings from the near future, which the real clock reading every frame
        // does not disturb): 5395 s left, over an hour
        let t0 = web_time::Instant::now() + Duration::from_secs(60);
        for i in 0..=50u64 {
            progress.done.store(460_000 + i * 10, Ordering::Relaxed);
            progress.eta_at(t0 + Duration::from_millis(i * 100));
        }
        let (start, label) = draw(&mut app, 10.0);
        assert_eq!(label.as_deref(), Some("46% · 1:29:55 left"));
        assert_eq!(start, first, "the first estimate, over an hour, starts where the text without one did");
        // a smaller total: under an hour, but not shown before a second has passed
        progress.total.store(600_000, Ordering::Relaxed);
        assert_eq!(draw(&mut app, 10.5), (start, label));
        let (later, label) = draw(&mut app, 11.0);
        assert_eq!(label.as_deref(), Some("77% · 23:15 left"));
        assert_eq!(later, start, "the shorter text starts where the longer one did");
    }
}
