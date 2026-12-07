//! Voice-over recording from the timeline: the audio track header's microphone button and the
//! Voice-Over Record Settings dialog. Recording itself is the engine's `audio.voiceover.*`
//! commands; this module ties them to playback (start from the capture start, restart the capture
//! when the audio clock really starts, stop with playback or after the post-roll past the Out
//! point) and draws the countdown.
//!
//! Automation ids: `timeline.track.<A1…>.voiceover` (click: record on that track / stop; right-
//! click: menu), `timeline.track.<A1…>.voiceover.settings` (menu entry), and in the dialog
//! `voiceover.source`, `voiceover.source.<i>`, `voiceover.input`, `voiceover.input.<i>`,
//! `voiceover.name`, `voiceover.countdown`, `voiceover.fullScreenProgram`, `voiceover.preroll`, `voiceover.postroll`,
//! `voiceover.ok`, `voiceover.cancel`; the countdown overlay is `voiceover.countdown.overlay`.
//! UI commands: `voiceover.recordToggle {track?}` and `voiceover.settingsDialog`.
//!
//! With the preference `fullScreenProgram` on (`audio.voiceover.settings`), starting a take enters
//! the full-screen Program view through `view.fullScreenProgram`, and the take's end leaves it the
//! same way. `UiState::voiceover_cinema` names the take the view now showing belongs to; it is
//! set only when that take entered it and cleared when the view is left by hand. [`tick`] (every
//! frame, also in the full-screen view) gives the view back once that take is gone, even if another
//! is already recording, however it went: stopped (also when saving the file failed and the take waits for a retry), played out
//! to the punch-out and post-roll, an input error, discarded. Only `voiceover.recordToggle` and the
//! track header's microphone (this panel's `toggle`) enter it; a bare `audio.voiceover.start` over the
//! control channel arms the engine and changes no layout, as it starts no playback either.

use crate::widgets::CenteredDialog as _;
use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, pos2, vec2};
use filmcraft_engine::voiceover::VoiceOverPrefs;
use filmcraft_project::TrackId;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

const RED: Color32 = Color32::from_rgb(0xd8, 0x50, 0x3f);

/// What the header button asked for.
pub enum Action {
    Toggle(TrackId),
    Settings,
}

#[derive(Clone, Default)]
struct Draft {
    prefs: VoiceOverPrefs,
    devices: Vec<String>,
    channels: u16,
}

fn draft_id() -> egui::Id {
    egui::Id::unique("voiceover-settings-draft")
}

/// The microphone button of an audio track header. Returns the requested action.
pub fn header_button(app: &mut FilmcraftApp, ui: &mut egui::Ui, track: TrackId, r: Rect, visible: Rect, label: &str, t: &Tokens) -> Option<Action> {
    let recording_here = app.session.voiceover.rec.as_ref().is_some_and(|x| x.track == track);
    let resp = ui.interact(r.intersect(visible), egui::Id::unique(("vo", track.0)), Sense::click());
    let painter = ui.painter().with_clip_rect(visible);
    if resp.hovered() {
        painter.rect_filled(r, 2.0, t.hover);
    }
    let col = if recording_here { RED } else { t.text_dim };
    icons::paint(&painter, r.shrink(1.0), Icon::Mic, col);
    let id = format!("timeline.track.{label}.voiceover");
    app.auto.add(&id, r, if recording_here { "Stop Voice-over Recording" } else { "Voice-over Record" });
    let mut act = None;
    if resp.clicked() {
        act = Some(Action::Toggle(track));
    }
    let resp = resp.on_hover_text(tl!("Voice-over record (right-click: Voice-Over Record Settings…)"));
    resp.context_menu(|ui| {
        let b = ui.button(tl!("Voice-Over Record Settings…"));
        app.auto.add(&format!("{id}.settings"), b.rect, "Voice-Over Record Settings…");
        if b.clicked() {
            act = Some(Action::Settings);
            ui.close();
        }
    });
    act
}

pub fn run(app: &mut FilmcraftApp, ctx: &egui::Context, a: Action) {
    let r = match a {
        Action::Toggle(t) => toggle(app, ctx, Some(t.0)),
        Action::Settings => {
            open_settings(app, ctx);
            Ok(Value::Null)
        }
    };
    if let Err(e) = r {
        app.ui.status = e;
    }
}

/// Start recording on `track` (None = the engine's choice), or stop the recording in progress.
pub fn toggle(app: &mut FilmcraftApp, ctx: &egui::Context, track: Option<u64>) -> Result<Value, String> {
    if app.session.voiceover.recording() {
        if app.playback.playing {
            app.stop(); // runs `audio.voiceover.stop` (see `on_stop`)
            return Ok(json!({"recording": false}));
        }
        return stop(app);
    }
    if app.playback.playing {
        app.stop();
    }
    // a previous take whose end no frame has seen yet gives its layout back before this one starts
    give_back_layout(app, ctx);
    let p = match track {
        Some(t) => json!({"track": t}),
        None => json!({}),
    };
    let r = app.session.execute("audio.voiceover.start", p).map_err(|e| e.to_string())?;
    // entered only once the take has started, so a start that fails never changes the layout
    enter_full_screen(app, ctx);
    let from = Tick(r["captureStart"].as_i64().unwrap_or(0));
    app.session.set_playhead(from);
    app.play(1.0);
    app.ui.status = tl!("Recording voice-over…").into();
    Ok(r)
}

fn stop(app: &mut FilmcraftApp) -> Result<Value, String> {
    let t = app.session.playhead();
    let r = app.session.execute("audio.voiceover.stop", json!({"time": t.0})).map_err(|e| e.to_string())?;
    app.ui.status = match r["path"].as_str() {
        Some(p) => tlf!("Voice-over recorded: {p}", p),
        None => tl!("Voice-over recording stopped (nothing recorded)").into(),
    };
    Ok(r)
}

/// With the preference on, show the Program monitor full screen for the take that just started,
/// unless it already is (then it stays, and is not the take's to give back).
fn enter_full_screen(app: &mut FilmcraftApp, ctx: &egui::Context) {
    app.ui.voiceover_cinema = None;
    if !app.session.prefs.voice_over.full_screen_program || app.ui.fullscreen_program {
        return;
    }
    // the same path as the menu, the shortcut and the control channel
    if let Some(Ok(_)) = crate::panels::keyboard::route(app, ctx, "view.fullScreenProgram", &json!({})) {
        app.ui.voiceover_cinema = app.session.voiceover.take();
    }
}

/// Settle the full-screen view a take entered: forget it when the user has left the view by hand
/// (the take goes on, and its end must not touch the layout), give it back once that take is no
/// longer recording or its capture has stopped awaiting a save.
fn give_back_layout(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(take) = app.ui.voiceover_cinema else { return };
    if !app.ui.fullscreen_program {
        app.ui.voiceover_cinema = None;
    } else if app.session.voiceover.take() != Some(take) || app.session.voiceover.awaiting_save() {
        // the take is over (a later one may already be recording), or it has stopped and its file
        // could not be saved yet: the error and the retry controls must not stay hidden behind the
        // full-screen view (the take stays for a retry)
        app.ui.voiceover_cinema = None;
        let _ = crate::panels::keyboard::route(app, ctx, "view.fullScreenProgram", &json!({}));
    }
}

/// Playback (and the audio clock) really started: capture from here.
pub fn on_play(app: &mut FilmcraftApp) {
    if app.session.voiceover.recording() {
        let t = app.session.playhead();
        if let Err(e) = app.session.execute("audio.voiceover.sync", json!({"time": t.0})) {
            app.ui.status = e.to_string();
        }
    }
}

/// Playback stopped: finish the take.
pub fn on_stop(app: &mut FilmcraftApp) {
    if app.session.voiceover.recording()
        && let Err(e) = stop(app)
    {
        app.ui.status = e;
    }
}

/// Countdown cue beeps of the recording in progress, for an output at `sr`: (start sample, tone).
pub fn cues(s: &filmcraft_engine::Session, sr: u32) -> (Vec<i64>, Vec<f32>) {
    match &s.voiceover.rec {
        Some(rec) if s.prefs.voice_over.countdown_sound_cues => {
            let at = filmcraft_engine::voiceover::cue_times(rec.capture_start, rec.record_start).into_iter().map(|t| t.to_units_floor(sr as i64)).collect();
            (at, filmcraft_engine::voiceover::cue_tone(sr))
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// Add the cue beeps that fall in the output block starting at device sample `cursor`.
pub fn mix_cues(buf: &mut [f32], ch: usize, cursor: i64, cues: &(Vec<i64>, Vec<f32>)) {
    let (at, tone) = cues;
    let ch = ch.max(1);
    let n = (buf.len() / ch) as i64;
    for &c in at {
        let (a, b) = (c.max(cursor), (c + tone.len() as i64).min(cursor + n));
        for i in a..b {
            let x = tone[(i - c) as usize];
            for s in &mut buf[(i - cursor) as usize * ch..(i - cursor + 1) as usize * ch] {
                *s += x;
            }
        }
    }
}

/// UI commands `voiceover.recordToggle {track?}` and `voiceover.settingsDialog`. The settings
/// dialog opens only for the menu (`dialogs`); from `engine.execute` (#1540) the command answers
/// the voice-over settings instead, as `audio.voiceover.settings` does.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, p: &Value, dialogs: bool) -> Option<Result<Value, String>> {
    match id {
        "voiceover.recordToggle" => {
            let track = match p.get("track") {
                None => None,
                Some(v) => {
                    let seq = app.session.active_sequence()?;
                    match filmcraft_engine::mixer::strip_ref(seq, v) {
                        Some(t) => Some(t.0),
                        None => return Some(Err(format!("no audio track {v}"))),
                    }
                }
            };
            Some(toggle(app, ctx, track))
        }
        "voiceover.settingsDialog" if !dialogs => Some(app.session.execute("audio.voiceover.settings", json!({})).map_err(|e| e.to_string())),
        "voiceover.settingsDialog" => {
            open_settings(app, ctx);
            Some(Ok(Value::Null))
        }
        _ => None,
    }
}

fn open_settings(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let v = app.session.execute("audio.voiceover.settings", json!({})).unwrap_or_default();
    let d = Draft {
        prefs: app.session.prefs.voice_over.clone(),
        devices: v["devices"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        channels: v["channels"].as_u64().unwrap_or(0) as u16,
    };
    ctx.data_mut(|m| m.insert_temp(draft_id(), Some(d)));
}

/// Every frame outside the full-screen view: the settings dialog and [`tick`].
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    settings_dialog(app, ctx);
    tick(app, ctx);
}

/// Every frame, also in the full-screen Program view (where no dialog is drawn): the layout the
/// take entered, the countdown overlay, and the punch-out + post-roll stop.
pub fn tick(app: &mut FilmcraftApp, ctx: &egui::Context) {
    give_back_layout(app, ctx);
    let Some(rec) = app.session.voiceover.rec.clone() else { return };
    let input_error = app.session.voiceover.input.as_ref().and_then(|input| input.error());
    if input_error.is_some() {
        // The engine's stop command discards the failed take and reports the device error. Stop
        // playback too, so the overlay cannot keep claiming that voice-over is recording.
        app.stop();
        give_back_layout(app, ctx);
        return;
    }
    if !app.playback.playing {
        return;
    }
    let now = app.session.playhead();
    if let Some(out) = rec.punch_out {
        let post = Tick::from_seconds_f64(app.session.prefs.voice_over.postroll_seconds);
        if now >= out + post {
            app.stop();
            give_back_layout(app, ctx);
            return;
        }
    }
    let screen = ctx.content_rect();
    let text = if now < rec.record_start {
        let left = (rec.record_start - now).seconds().ceil().max(1.0) as i64;
        format!("{left}")
    } else if rec.punch_out.is_some_and(|o| now >= o) {
        tl!("Post-roll").into()
    } else {
        tl!("● Recording").into()
    };
    let r = Rect::from_center_size(pos2(screen.center().x, screen.min.y + 90.0), vec2(220.0, 64.0));
    egui::Area::new(egui::Id::unique("voiceover-countdown")).order(egui::Order::Foreground).fixed_pos(r.min).interactable(false).show(ctx, |ui| {
        let p = ui.painter();
        p.rect_filled(r, 8.0, Color32::from_black_alpha(180));
        p.rect_stroke(r, 8.0, Stroke::new(2.0, RED), egui::StrokeKind::Inside);
        p.text(r.center(), Align2::CENTER_CENTER, &text, Tokens::semibold(if text.len() <= 2 { 36.0 } else { 20.0 }), Color32::WHITE);
        // the overlay is drawn, not a widget: give it a name and announce each change (the
        // countdown numbers, then "Recording"), also in the full-screen view where nothing else is
        let resp = ui.allocate_rect(r, Sense::hover());
        let spoken = text.trim_start_matches('●').trim().to_string();
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, spoken.clone()));
        if ctx.has_accesskit_node(resp.id) {
            ctx.accesskit_node_builder(resp.id, |node| node.set_live(egui::accesskit::Live::Polite));
        }
    });
    app.auto.add("voiceover.countdown.overlay", r, &text);
    ctx.request_repaint();
}

fn settings_dialog(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(Some(mut d)) = ctx.data(|m| m.get_temp::<Option<Draft>>(draft_id())) else { return };
    crate::widgets::revert_drag_on_escape(ctx, egui::Id::unique("voiceover-settings-before-drag"), &mut d);
    let mut elems: Vec<(String, Rect, String)> = Vec::new();
    let mut close = false;
    let mut apply = false;
    let mut discard = false;
    let accent = app.tokens.accent;
    // the title is translated; the window keeps one id whatever the interface language
    let id = egui::Id::unique("voiceover-settings");
    egui::Window::new(tl!("Voice-Over Record Settings")).id(id).collapsible(false).resizable(false).centered(ctx).show(ctx, |ui| {
        egui::Grid::new("voiceover-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label(tl!("Name:"));
            let r = crate::widgets::accessible_name(ui.add(egui::TextEdit::singleline(&mut d.prefs.name).desired_width(220.0)), "Name");
            elems.push(("voiceover.name".into(), r.rect, d.prefs.name.clone()));
            ui.end_row();
            ui.label(tl!("Source:"));
            let shown = if d.prefs.source.is_empty() { tl!("Default Input").to_string() } else { d.prefs.source.clone() };
            let previous_source = d.prefs.source.clone();
            let cb = crate::legacy_dropdown::Dropdown::from_id_salt("voiceover-source").selected_text(&shown).width(220.0).show_ui(ui, |ui| {
                let mut opts = vec![(String::new(), tl!("Default Input").to_string())];
                opts.extend(d.devices.iter().map(|x| (x.clone(), x.clone())));
                for (i, (val, label)) in opts.into_iter().enumerate() {
                    let r = ui.selectable_label(d.prefs.source == val, &label);
                    elems.push((format!("voiceover.source.{i}"), r.rect, label));
                    if r.clicked() {
                        d.prefs.source = val;
                    }
                }
            });
            elems.push(("voiceover.source".into(), cb.response.rect, shown));
            if d.prefs.source != previous_source {
                let device = if d.prefs.source.is_empty() { app.session.prefs.audio_hardware.default_input.as_str() } else { d.prefs.source.as_str() };
                if let Some(input) = app.session.voiceover.input.as_ref() {
                    d.channels = input.channels(device);
                    d.prefs.input_channel = d.prefs.input_channel.min(u32::from(d.channels.saturating_sub(1)));
                }
            }
            ui.end_row();
            ui.label(tl!("Input:"));
            let n = u32::from(d.channels.clamp(1, 64));
            d.prefs.input_channel = d.prefs.input_channel.min(63);
            let cur = tlf!("Channel {n}", n = d.prefs.input_channel + 1);
            let cb = crate::legacy_dropdown::Dropdown::from_id_salt("voiceover-input").selected_text(&cur).width(220.0).show_ui(ui, |ui| {
                for c in 0..n.max(d.prefs.input_channel + 1) {
                    let label = tlf!("Channel {n}", n = c + 1);
                    let r = ui.selectable_label(d.prefs.input_channel == c, &label);
                    elems.push((format!("voiceover.input.{c}"), r.rect, label));
                    if r.clicked() {
                        d.prefs.input_channel = c;
                    }
                }
            });
            elems.push(("voiceover.input".into(), cb.response.rect, cur));
            ui.end_row();
            ui.label("");
            let r = ui.checkbox(&mut d.prefs.countdown_sound_cues, tl!("Countdown Sound Cues"));
            elems.push(("voiceover.countdown".into(), r.rect, "Countdown Sound Cues".into()));
            ui.end_row();
            ui.label("");
            let r = ui.checkbox(&mut d.prefs.full_screen_program, tl!("Full-screen Program while recording"));
            elems.push(("voiceover.fullScreenProgram".into(), r.rect, "Full-screen Program while recording".into()));
            ui.end_row();
            ui.label(tl!("Pre-roll:"));
            let r = ui.add(crate::widgets::number_drag(&mut d.prefs.preroll_seconds).speed(0.1).range(0.0..=60.0).suffix(tl!(" seconds")));
            elems.push(("voiceover.preroll".into(), r.rect, format!("{}", d.prefs.preroll_seconds)));
            ui.end_row();
            ui.label(tl!("Post-roll:"));
            let r = ui.add(crate::widgets::number_drag(&mut d.prefs.postroll_seconds).speed(0.1).range(0.0..=60.0).suffix(tl!(" seconds")));
            elems.push(("voiceover.postroll".into(), r.rect, format!("{}", d.prefs.postroll_seconds)));
            ui.end_row();
        });
        ui.label(
            RichText::new(tl!("Playback starts the pre-roll before the playhead (or the In point); with In/Out marked, recording punches in and out there."))
                .weak()
                .small(),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if app.session.voiceover.recording() {
                let r = ui.button(tl!("Discard take"));
                elems.push(("voiceover.discard".into(), r.rect, "Discard the active take".into()));
                if r.clicked() {
                    discard = true;
                }
            }
            let c = ui.button(tl!("Cancel"));
            elems.push(("voiceover.cancel".into(), c.rect, "Cancel".into()));
            if c.clicked() {
                close = true;
            }
            let o = ui.add(egui::Button::new(RichText::new(tl!("OK")).color(Color32::WHITE)).fill(accent));
            elems.push(("voiceover.ok".into(), o.rect, "OK".into()));
            if o.clicked() {
                apply = true;
            }
        });
    });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if discard {
        match app.session.execute("audio.voiceover.stop", json!({"discard":true})) {
            Ok(_) => {
                if app.playback.playing {
                    app.stop();
                }
                app.ui.status = tl!("Voice-over take discarded").into();
                close = true;
            }
            Err(error) => app.ui.status = error.to_string(),
        }
    }
    if crate::widgets::escape_closes(ctx) {
        close = true;
    }
    if apply {
        let v = &d.prefs;
        let p = json!({
            "source": v.source,
            "inputChannel": v.input_channel,
            "name": v.name,
            "countdownSoundCues": v.countdown_sound_cues,
            "prerollSeconds": v.preroll_seconds,
            "postrollSeconds": v.postroll_seconds,
            "fullScreenProgram": v.full_screen_program,
        });
        match app.session.execute("audio.voiceover.settings", p) {
            Ok(_) => close = true,
            Err(e) => app.ui.status = e.to_string(),
        }
    }
    ctx.data_mut(|m| m.insert_temp(draft_id(), if close { None } else { Some(d) }));
}
