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
        // The hint gets its share of the bar: a long job label may shorten itself, never the hint
        // down to nothing. This depends on the window, so a resize refits even inside the
        // once-a-second throttle below.
        let hint_room = 160.0_f32.min(sb.width() * 0.25);
        let limit = (bar.min.x - 8.0 - (sb.min.x + 10.0) - hint_room).max(0.0);
        let shown = match self.job_text.take().filter(|s| s.job == job.id) {
            Some(s) if (s.at..s.at + panels::JobText::EVERY).contains(&now) && (s.limit - limit).abs() <= 0.5 => s,
            old => {
                // The job's own verb: an export says "Exporting", while ingesting, proxies,
                // scene detection and mask tracking say what they are. Calling every one of them
                // "Exporting" told the user the wrong thing was running (#4394 reported the
                // tracking job as "Exporting 0%").
                let verb = job_verb(&job.label);
                let label = format!("{:.0}%{}", f * 100.0, eta.map(panels::left_text).unwrap_or_default());
                // room from the start for 100 % and the longest time shown (99:59:59), so no estimate
                // moves the start of the text
                let room_tail = format!("… 100%{}", panels::left_text(std::time::Duration::from_secs(100 * 3600 - 1)));
                let tail = format!("… {label}");
                let tail_width = [&tail, &room_tail].map(|s| widgets::tabular_text(p, s, &font, t.text_dim).1).into_iter().fold(0.0_f32, f32::max);
                let (text, room) = if limit >= tail_width {
                    let verb = fit_text(p, &verb, limit - tail_width, &font, t.text_dim);
                    // A verb that already ends in an ellipsis does not need a second one.
                    let sep = if verb.ends_with('…') { " " } else { "… " };
                    let room_tail = room_tail.trim_start_matches('…').trim_start();
                    (format!("{verb}{sep}{label}"), format!("{verb}{sep}{room_tail}"))
                } else {
                    // Narrower than the progress label itself: keep what fits of the label.
                    let tail = fit_text(p, &label, limit, &font, t.text_dim);
                    (tail.clone(), tail)
                };
                let width = [&text, &room]
                    .map(|s| widgets::tabular_text(p, s, &font, t.text_dim).1)
                    .into_iter()
                    .fold(old.map_or(0.0, |o| o.width), f32::max)
                    .min(limit);
                panels::JobText { job: job.id, at: now, text, label, width, limit }
            }
        };
        let start = bar.min.x - 8.0 - shown.width;
        widgets::paint_tabular(p, egui::pos2(start, sb.center().y), widgets::tabular_text(p, &shown.text, &font, t.text_dim).0, t.text_dim);
        let left = shown.label.clone();
        self.job_text = Some(shown);
        let resp = ui.interact(cancel, egui::Id::unique(("job-cancel", job.id)), egui::Sense::click());
        let c = if resp.hovered() { t.hot_text } else { t.text_dim };
        let k = 3.5;
        p.line_segment([cancel.center() - egui::vec2(k, k), cancel.center() + egui::vec2(k, k)], egui::Stroke::new(1.4, c));
        p.line_segment([cancel.center() + egui::vec2(-k, k), cancel.center() + egui::vec2(k, -k)], egui::Stroke::new(1.4, c));
        self.auto.add("status.job.cancel", cancel, &format!("Cancel {}", job.label));
        self.auto.add("status.job.progress", bar, &left);
        if resp.on_hover_text(tl!("Cancel")).clicked() {
            job.progress.cancel.store(true, Ordering::Relaxed);
            self.watched_render = None;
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

/// The verb the status bar shows for a running job. Export jobs say "Exporting" even when their
/// label names the file; other jobs translate a stable English template before its arguments are
/// filled in, because a formatted label never matches the exact-match catalog.
fn job_verb(label: &str) -> String {
    if label == "Exporting" || ["Export ", "Quick Export ", "Queue: "].iter().any(|p| label.starts_with(p)) {
        return tl!("Exporting").to_string();
    }
    if let Some(clips) = label.strip_prefix("Ingest: transcode ").and_then(|r| r.strip_suffix(" clip(s)")) {
        return tlf!("Ingest: transcode {clips} clip(s)", clips = clips);
    }
    if let Some(rest) = label.strip_prefix("Scene Edit Detection (") {
        if let Some(n) = rest.strip_suffix(" clips)") {
            return tlf!("Scene Edit Detection ({clips} clips)", clips = n);
        }
        if let Some(n) = rest.strip_suffix(" clip)") {
            return tlf!("Scene Edit Detection ({clips} clip)", clips = n);
        }
    }
    if let Some(rest) = label.strip_prefix("Create Proxies (") {
        if let Some(n) = rest.strip_suffix(" clips)") {
            return tlf!("Create Proxies ({clips} clips)", clips = n);
        }
        if let Some(n) = rest.strip_suffix(" clip)") {
            return tlf!("Create Proxies ({clips} clip)", clips = n);
        }
    }
    if let Some(rest) = label.strip_prefix("Rendering ") {
        if let Some(n) = rest.strip_suffix(" preview segments") {
            return tlf!("Rendering {segments} preview segments", segments = n);
        }
        if let Some(n) = rest.strip_suffix(" preview segment") {
            return tlf!("Rendering {segments} preview segment", segments = n);
        }
    }
    if let Some(rest) = label.strip_prefix("Track ")
        && let Some((mask, direction)) = rest.rsplit_once(" (")
        && let Some(direction) = direction.strip_suffix(')')
    {
        let direction = match direction {
            "backward" => tl!("backward").to_string(),
            "forward" => tl!("forward").to_string(),
            _ => crate::i18n::t(label).to_string(),
        };
        return tlf!("Track {mask} ({direction})", mask = mask, direction = direction.as_str());
    }
    if let Some(name) = label.strip_prefix("Project Manager: ") {
        return tlf!("Project Manager: {name}", name = name);
    }
    if let Some(package) = label.strip_prefix("Downloading ") {
        return tlf!("Downloading {package}", package = package);
    }
    crate::i18n::t(label).to_string()
}

/// `text` shortened with a trailing ellipsis until it fits `room` points.
fn fit_text(p: &egui::Painter, text: &str, room: f32, font: &egui::FontId, color: egui::Color32) -> String {
    if widgets::tabular_text(p, text, font, color).1 <= room {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let candidate = format!("{out}{ch}…");
        if widgets::tabular_text(p, &candidate, font, color).1 > room {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() { String::new() } else { format!("{out}…") }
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

    /// Narrowing the window refits the running job at once: the cached label must not keep its
    /// old width until the once-a-second progress refresh and cover the hint.
    #[test]
    fn narrowing_a_running_job_refits_before_the_progress_throttle_expires() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let job = filmcraft_engine::Job {
            id: 11,
            label: "Ingest: transcode a clip whose name takes a lot of room".into(),
            progress: Default::default(),
            result: Default::default(),
        };
        let progress = job.progress.clone();
        progress.total.store(1_000_000, Ordering::Relaxed);
        progress.done.store(460_000, Ordering::Relaxed);
        app.session.jobs.push(job);
        let (ctx, t) = (egui::Context::default(), Tokens::for_kind(crate::theme::ThemeKind::Dark));
        let draw = |app: &mut FilmcraftApp, sb: egui::Rect, now: f64| {
            app.set_now_for_test(now);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                app.job_status(ui, sb, &t);
            })
            .textures_delta
            .clear();
        };
        let wide = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 24.0));
        draw(&mut app, wide, 10.0);
        let wide_width = app.job_text.as_ref().expect("wide label").width;
        // Inside JobText::EVERY: the throttle alone would reuse the wide fit.
        let narrow = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 24.0));
        draw(&mut app, narrow, 10.5);
        let limit = {
            let cancel_x = narrow.max.x - 14.0;
            let bar_min = cancel_x - 128.0;
            let hint_room = 160.0_f32.min(narrow.width() * 0.25);
            (bar_min - 8.0 - (narrow.min.x + 10.0) - hint_room).max(0.0)
        };
        let shown = app.job_text.as_ref().expect("the narrow label");
        assert!(wide_width > limit, "the fixture must start with a label wider than the narrow room: {wide_width} vs {limit}");
        assert!(shown.width <= limit + 0.01, "the label still covers the hint: {} > {limit}", shown.width);
    }

    /// A background job that is not an export says what it is doing. Mask tracking, ingest,
    /// proxies and scene detection all run as jobs; the status bar called every one "Exporting".
    #[test]
    fn a_background_job_that_is_not_an_export_shows_its_own_label() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.jobs.push(filmcraft_engine::Job {
            id: 9,
            label: "Ingest: transcode 2 clip(s)".into(),
            progress: Default::default(),
            result: Default::default(),
        });
        let (ctx, t) = (egui::Context::default(), Tokens::for_kind(crate::theme::ThemeKind::Dark));
        let sb = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 24.0));
        ctx.run_ui(egui::RawInput::default(), |ui| {
            app.job_status(ui, sb, &t);
        })
        .textures_delta
        .clear();
        let text = app.job_text.as_ref().expect("the job text is drawn").text.clone();
        assert!(text.starts_with("Ingest: transcode 2 clip(s)…"), "{text}");
        assert!(!text.starts_with("Exporting"), "an ingest is not an export: {text}");
    }

    /// An export's label names its file; the status bar still says "Exporting" in the interface
    /// language, because the file name is not a catalog entry.
    #[test]
    fn an_export_job_shows_the_exporting_verb() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.jobs.push(filmcraft_engine::Job { id: 10, label: "Export movie.mp4".into(), progress: Default::default(), result: Default::default() });
        let (ctx, t) = (egui::Context::default(), Tokens::for_kind(crate::theme::ThemeKind::Dark));
        let sb = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 24.0));
        ctx.run_ui(egui::RawInput::default(), |ui| {
            app.job_status(ui, sb, &t);
        })
        .textures_delta
        .clear();
        let text = app.job_text.as_ref().expect("the job text is drawn").text.clone();
        assert!(text.starts_with("Exporting… "), "{text}");
        assert!(!text.contains("movie.mp4"), "the file name is not the verb: {text}");
    }

    /// A long job label shortens itself instead of pushing the contextual hint to zero width.
    #[test]
    fn a_long_label_leaves_the_hint_room_on_a_narrow_bar() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.jobs.push(filmcraft_engine::Job {
            id: 11,
            label: format!("Track {} (forward)", "a-very-long-mask-name".repeat(12)),
            progress: Default::default(),
            result: Default::default(),
        });
        let (ctx, t) = (egui::Context::default(), Tokens::for_kind(crate::theme::ThemeKind::Dark));
        let sb = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 24.0));
        let mut start = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            start = app.job_status(ui, sb, &t);
        })
        .textures_delta
        .clear();
        let start = start.expect("the job text is drawn");
        assert!(start >= sb.min.x + 10.0 + 100.0, "the hint keeps room before the job text: starts at {start}");
        let text = app.job_text.as_ref().expect("the job text is drawn").text.clone();
        assert!(text.chars().count() < 80, "the label was shortened: {text}");
    }
}
