//! Audio Track Mixer and Audio Clip Mixer.
//!
//! Track Mixer strips (audio tracks, submixes, Mix): effect and send slots (behind the ▸
//! disclosure), input mapping, output assignment, pan knob, automation mode, M / S / R, fader with
//! a dB scale, stereo meters fed by the playing mix, the fader value and the strip name. Every
//! control goes through `mixer.*` commands: fader and knob drags are `mixer.touch` while held and
//! `mixer.release` when let go, so they are heard live during playback and recorded as automation
//! in Latch / Touch / Write mode.
//!
//! Automation ids: `mixer.<A1|S1|Mix>.<fader|value|pan|panValue|mode|mute|solo|record|output|input|
//! fx.<slot>|send.<slot>|meter|name>`, popup entries below them (`mixer.A1.mode.Touch`…), the
//! effects disclosure `mixer.showEffects`, and the footer transport `mixer.transport.<command>`.
//! The Clip Mixer uses `clipMixer.A1.<fader|value|pan|mute|solo|keyframe|mode>`, and `clipMixer.scroll`
//! when its strips, narrowed to fit the panel, still do not fit.
//!
//! Strips feeding a 5.1 submix or Mix show the 5.1 panner instead of the pan knob: a puck in the
//! listening square (`mixer.A1.pan51`, drag; double-click: front centre) with Center % and LFE
//! controls (`mixer.A1.pan51.center`, `mixer.A1.pan51.lfe`). Meters show one bar per channel
//! (six for 5.1 strips). The panel menu (`mixer.menu`) holds Show/Hide Tracks (`mixer.menu.showHide`,
//! then `mixer.showHide.<A1|S1>` per strip) and Meter Input(s) Only (`mixer.menu.meterInputOnly`),
//! which are also the commands `mixer.showHideTracks` and `mixer.meterInputOnly`.

use std::collections::HashMap;

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_engine::mixer::strip_label;
use filmcraft_project::mixer::{
    FADER_MAX_DB, FADER_MIN_DB, LANE_MUTE, LANE_PAN, LANE_PAN51_CENTER, LANE_PAN51_LFE, LANE_PAN51_X, LANE_PAN51_Y, LANE_VOLUME, MASTER_STRIP,
};
use filmcraft_project::{AutomationMode, InputMap, Sequence, Track, TrackId};
use filmcraft_time::{TimeDisplay, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::widgets::HotNumberOptions;

// ------------------------------------------------------------------------------------- fader law

/// Fader taper: (dB, position 0 … 1). Our own law: most of the travel around unity gain.
const TAPER: [(f64, f32); 10] =
    [(-96.0, 0.0), (-60.0, 0.05), (-40.0, 0.14), (-30.0, 0.24), (-20.0, 0.38), (-12.0, 0.52), (-6.0, 0.64), (0.0, 0.76), (6.0, 0.88), (15.0, 1.0)];
/// Labels on the fader scale.
const SCALE: [f64; 10] = [15.0, 6.0, 0.0, -6.0, -12.0, -20.0, -30.0, -40.0, -60.0, -96.0];
const STRIP_W: f32 = 98.0;
/// Narrowest Clip Mixer strip: the M / S / keyframe buttons side by side.
const CLIP_STRIP_MIN_W: f32 = 66.0;
const SLOT_H: f32 = 15.0;
const RED: Color32 = Color32::from_rgb(0xd8, 0x50, 0x3f);
const MUTE_ON: Color32 = Color32::from_rgb(0x2d, 0x9d, 0x78);
const SOLO_ON: Color32 = Color32::from_rgb(0xf0, 0xf0, 0x4f);

/// Fader position (0 bottom … 1 top) of a dB value.
pub fn db_to_pos(db: f64) -> f32 {
    if db <= TAPER[0].0 {
        return 0.0;
    }
    for w in TAPER.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if db <= d1 {
            return p0 + (p1 - p0) * ((db - d0) / (d1 - d0)) as f32;
        }
    }
    1.0
}

/// dB value of a fader position.
pub fn pos_to_db(p: f32) -> f64 {
    let p = p.clamp(0.0, 1.0);
    for w in TAPER.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if p <= p1 {
            let db = d0 + (d1 - d0) * ((p - p0) / (p1 - p0)) as f64;
            return if db <= FADER_MIN_DB + 0.5 { FADER_MIN_DB } else { db };
        }
    }
    FADER_MAX_DB
}

fn db_text(db: f64) -> String {
    if db <= FADER_MIN_DB { "-∞".into() } else { format!("{db:.1}") }
}

// ------------------------------------------------------------------------------------- meters

/// Meter key of the recording input (Meter Input(s) Only).
pub const INPUT_METER: u64 = u64::MAX - 1;

/// Per-strip meter state, `strip id → [level, peak]` per channel (dBFS; 2 channels, or 6 for 5.1
/// strips), fed by the playing mix ([`filmcraft_render::mixer::LiveMix`]) with fast attack and a
/// 20 dB/s fall (peak holds 6 dB/s) while live, dropping within a quarter second after Stop. [`INPUT_METER`] holds the voice-over input.
pub fn poll_meters(app: &mut FilmcraftApp, ui: &egui::Ui) -> HashMap<u64, Vec<[f32; 2]>> {
    let id = egui::Id::unique("mixer-meters");
    let frame = ui.ctx().cumulative_frame_nr();
    let (last, mut st): (u64, HashMap<u64, Vec<[f32; 2]>>) = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    if last == frame && frame != 0 {
        return st;
    }
    // without an audio device, the loudness feed is what mixes the programme (and posts meters)
    super::meters::feed_loudness(app);
    let mut fresh: Vec<(u64, Vec<f32>)> = app.session.previews.live.take_meters().into_iter().map(|(k, v)| (k.0, v)).collect();
    filmcraft_engine::voiceover::post_input_meter(&mut app.session);
    let input = app.session.previews.live.take_input_meter();
    if !input.is_empty() {
        fresh.push((INPUT_METER, input));
    }
    // scrubbing plays through the same mixer, so its grains move the meters too
    let live = app.playback.playing || app.session.voiceover.recording() || app.scrub.is_open();
    // Once stopped, bars and peak holds drop within a quarter second instead of easing down for
    // seconds, which read as audio still playing.
    let (level_fall, peak_fall) = if live { (20.0, 6.0) } else { (360.0, 360.0) };
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    for v in st.values_mut() {
        for m in v.iter_mut() {
            m[0] = (m[0] - level_fall * dt).max(-90.0);
            m[1] = (m[1] - peak_fall * dt).max(-90.0);
        }
    }
    if live {
        for (k, p) in fresh {
            let e = st.entry(k).or_default();
            if e.len() != p.len() {
                *e = vec![[-90.0; 2]; p.len()];
            }
            for (m, x) in e.iter_mut().zip(&p) {
                let l = 20.0 * x.max(1e-6).log10();
                m[0] = m[0].max(l);
                m[1] = m[1].max(l);
            }
        }
    }
    // After Stop, levels and peak holds still fall. Keep animating without pointer input until
    // both reach the floor, then let the idle window sleep (#1062).
    if live || st.values().flatten().any(|meter| meter.iter().any(|db| db.is_finite() && *db > -90.0)) {
        ui.ctx().request_repaint();
    }
    ui.data_mut(|d| d.insert_temp(id, (frame, st.clone())));
    st
}

/// One bar per channel (level, peak hold) with a clip light on top; 5.1 meters carry channel names.
fn draw_meters(ui: &egui::Ui, r: Rect, m: &[[f32; 2]], channels: usize, t: &Tokens) {
    let p = ui.painter();
    // a hardware meter: a well set into the strip, LED segments, and a clip light that glows
    crate::metal::well(p, r, 3, t.meter_bg);
    let n = channels.max(1);
    let gap = if n > 2 { 1.0 } else { 2.0 };
    let w = (r.width() - gap * (n as f32 - 1.0)) / n as f32;
    for c in 0..n {
        let v = m.get(c).copied().unwrap_or([-90.0; 2]);
        let br = Rect::from_min_size(pos2(r.min.x + c as f32 * (w + gap), r.min.y + 7.0), vec2(w, r.height() - 7.0));
        crate::widgets::meter_bar(p, br, v[0], v[1], t);
        let lr = Rect::from_min_size(pos2(br.min.x, r.min.y + 1.0), vec2(w, 4.0));
        if v[1] >= -0.1 {
            crate::metal::lit(p, lr, 1, RED);
        } else {
            crate::metal::well(p, lr, 1, t.meter_clip_off);
        }
    }
}

/// Meter levels for the automation label, one per channel (silent channels read -90.0).
fn meter_text(m: &[[f32; 2]], channels: usize) -> String {
    (0..channels).map(|c| format!("{:.1}", m.get(c).map_or(-90.0, |v| v[0]))).collect::<Vec<_>>().join(" / ")
}

// ------------------------------------------------------------------------------------- helpers

struct Ctx<'a> {
    t: Tokens,
    seq: &'a Sequence,
    now: filmcraft_time::Tick,
    recording: bool,
    acts: Vec<(String, Value)>,
}

impl Ctx<'_> {
    fn cmd(&mut self, id: &str, p: Value) {
        self.acts.push((id.to_string(), p));
    }
}

/// The value a control shows: a held override, else the automation (or static value) at the playhead.
fn shown(app: &FilmcraftApp, tr: &Track, lane: &str, now: filmcraft_time::Tick) -> f64 {
    app.session.previews.live.get(tr.id, lane).map(|o| o.value).unwrap_or_else(|| tr.lane_value(lane, now))
}

fn small_text(ui: &egui::Ui, pos: egui::Pos2, align: Align2, s: &str, size: f32, c: Color32) {
    ui.painter().text(pos, align, s, Tokens::ui(size), c);
}

/// A channel strip's faceplate: brushed metal with a screw in each bottom corner, each strip's
/// screws turned its own way (from `seed`) as on a real desk.
fn paint_strip_plate(p: &egui::Painter, sr: Rect, seed: u64, t: &Tokens) {
    crate::metal::plate(p, sr, 6, t.control_surface);
    let turn = (seed % 7) as f32 * 0.9;
    for (k, o) in [sr.left_bottom() + vec2(8.0, -7.0), sr.right_bottom() + vec2(-8.0, -7.0)].into_iter().enumerate() {
        crate::metal::screw(p, o, 2.8, turn + k as f32 * 1.3);
    }
}

/// The cap of a fader whose groove is `track`, centred at height `cy`.
fn fader_cap(track: Rect, cy: f32) -> Rect {
    // narrow enough to leave the scale labels to its left uncovered
    Rect::from_center_size(pos2(track.center().x, cy), vec2(20.0, 26.0))
}

/// A console fader: a black groove lit in `col` from the cap down, and a wedge cap with grip
/// ridges and an index line in `col`. `hover` brightens the cap.
fn paint_fader(p: &egui::Painter, track: Rect, cap: Rect, col: Color32, hover: bool) {
    let groove = track.expand2(vec2(1.5, 0.0));
    crate::metal::well(p, groove.expand(1.5), 4, Color32::BLACK);
    let lit = Rect::from_min_max(pos2(groove.min.x, cap.center().y), groove.max).shrink(1.0);
    if lit.height() > 0.0 {
        p.rect_filled(lit.expand(1.5), 3.0, col.gamma_multiply(0.16));
        p.rect_filled(lit, 2.0, col.gamma_multiply(0.75));
    }
    crate::metal::fader_cap(p, cap, col, hover);
}

/// A turned pan knob of radius `r` at `kc`: the value arc from the centre to `pan` (−100 … 100)
/// in `col`, around a knurled metal knob whose pointer shows the same value.
fn paint_knob(p: &egui::Painter, kc: egui::Pos2, r: f32, pan: f64, col: Color32, hover: bool, t: &Tokens) {
    let x = ((pan + 100.0) / 200.0).clamp(0.0, 1.0) as f32;
    crate::metal::knob_arc(p, kc, r + 4.0, 0.5, x, col);
    let angle = std::f32::consts::PI * (0.75 + 1.5 * x);
    crate::metal::knob(p, kc, r, angle, t.fader_knob, col, hover);
}

fn slot_box(ui: &mut egui::Ui, r: Rect, text: &str, filled: bool, dim: bool, t: &Tokens, id: egui::Id) -> egui::Response {
    let resp = ui.interact(r, id, Sense::click());
    ui.painter().rect_filled(r, 2.0, if resp.hovered() { t.hover } else { t.field_bg });
    ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    let col = if !filled || dim { t.text_faint } else { t.text };
    let galley = ui.painter().layout_no_wrap(text.to_string(), Tokens::ui(10.0), col);
    let clip = ui.painter().with_clip_rect(r.shrink(1.0).intersect(ui.clip_rect()));
    clip.galley(pos2(r.min.x + 4.0, r.center().y - galley.size().y / 2.0), galley, col);
    icons::paint(ui.painter(), Rect::from_center_size(pos2(r.max.x - 7.0, r.center().y), vec2(7.0, 7.0)), Icon::ChevronDown, t.text_dim);
    resp
}

/// The DSP-backed audio effects that can go in an insert slot.
fn insert_effects() -> Vec<&'static filmcraft_project::EffectDef> {
    filmcraft_project::effect_defs()
        .iter()
        .filter(|d| d.kind == filmcraft_project::EffectKind::Audio && !d.intrinsic && filmcraft_render::audio_fx::supported(d.id))
        .collect()
}

/// Submixes a strip may route to (all of them for tracks; only later ones for submixes).
fn targets(seq: &Sequence, id: TrackId) -> Vec<&Track> {
    let me = seq.submix_tracks.iter().position(|t| t.id == id);
    seq.submix_tracks.iter().enumerate().filter(|(i, _)| me.is_none_or(|m| *i > m)).map(|(_, t)| t).collect()
}

// ------------------------------------------------------------------------------------- track mixer

/// Egui memory key of the open Show/Hide Tracks dialog.
const SHOW_HIDE_TRACKS_OPEN: &str = "mixer-show-hide-open";

/// The key the Audio Track Mixer menu shows for `id`: its Audio Track Mixer binding, else its
/// application-wide one; empty when it has neither.
fn panel_key(app: &FilmcraftApp, id: &str) -> String {
    let bindings = app.session.shortcuts.for_command(id);
    let b = bindings.iter().find(|b| b.panel.as_deref() == Some("Audio Track Mixer")).or_else(|| bindings.iter().find(|b| b.panel.is_none()));
    b.map(|b| crate::menus::shortcut_text(&b.keys)).unwrap_or_default()
}

/// Show/Hide Tracks… (`mixer.showHideTracks`): shows the Audio Track Mixer and opens its dialog.
pub(crate) fn open_show_hide_tracks(app: &mut FilmcraftApp, ctx: &egui::Context) -> Value {
    app.show_panel(crate::dock::PanelKind::AudioTrackMixer);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(SHOW_HIDE_TRACKS_OPEN), true));
    json!({"dialog": "showHideTracks"})
}

/// Meter Input(s) Only (`mixer.meterInputOnly`, `{"on":bool?}`): sets the option, or toggles it
/// without `on`. Parameters that are neither an object nor null are an error.
pub(crate) fn set_meter_input_only(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    if !params.is_object() && !params.is_null() {
        return Err("command parameters must be an object".into());
    }
    let on = match params.get("on") {
        None | Some(Value::Null) => !app.ui.mixer_meter_input_only,
        Some(v) => v.as_bool().ok_or("`on` must be true or false")?,
    };
    app.ui.mixer_meter_input_only = on;
    Ok(json!({"meterInputOnly": on}))
}

pub fn track_mixer(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    // Keep the immutable project snapshot alive while UI commands mutate the session.
    // Cloning a sequence here copies every clip and effect on every redraw.
    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        crate::dock::placeholder(ui, rect, &t, tl!("(no sequence)"));
        return;
    };
    let meters = poll_meters(app, ui);
    let mut cx = Ctx { t, seq, now: app.session.playhead(), recording: app.session.mixrec.active(), acts: Vec::new() };
    let footer = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 34.0), rect.max);
    let body = Rect::from_min_max(pos2(rect.min.x, rect.min.y + 2.0), pos2(rect.max.x, footer.min.y));
    // effects / sends disclosure at the left edge
    let arrow = Rect::from_min_size(pos2(body.min.x + 2.0, body.min.y + 4.0), vec2(14.0, 18.0));
    let aresp = ui.interact(arrow, egui::Id::unique("mixer-fx-toggle"), Sense::click()).on_hover_text(tl!("Show/Hide Effects and Sends"));
    icons::paint(ui.painter(), arrow.shrink(2.0), if app.ui.mixer_fx_open { Icon::ChevronDown } else { Icon::ChevronRight }, t.icon);
    app.auto.add("mixer.showEffects", arrow, "Show/Hide Effects and Sends");
    if aresp.clicked() {
        app.ui.mixer_fx_open = !app.ui.mixer_fx_open;
    }
    // panel menu: Show/Hide Tracks, Meter Input(s) Only
    let menu_r = Rect::from_min_size(pos2(body.min.x + 2.0, body.min.y + 26.0), vec2(14.0, 18.0));
    let mresp = ui.interact(menu_r, egui::Id::unique("mixer-menu"), Sense::click()).on_hover_text(tl!("Audio Track Mixer menu"));
    icons::paint(ui.painter(), menu_r.shrink(2.0), Icon::Hamburger, if mresp.hovered() { t.tab_text_active } else { t.icon });
    app.auto.add("mixer.menu", menu_r, "Audio Track Mixer menu");
    let show_hide_id = egui::Id::unique(SHOW_HIDE_TRACKS_OPEN);
    let mut show_hide: bool = ui.data(|d| d.get_temp(show_hide_id)).unwrap_or(false);
    let (show_hide_key, meter_input_key) = (panel_key(app, "mixer.showHideTracks"), panel_key(app, "mixer.meterInputOnly"));
    egui::Popup::menu(&mresp).show(|ui| {
        let r = ui.add(egui::Button::new(tl!("Show/Hide Tracks…")).shortcut_text(show_hide_key));
        app.auto.add("mixer.menu.showHide", r.rect, "Show/Hide Tracks…");
        if r.clicked() {
            show_hide = true;
        }
        let on = app.ui.mixer_meter_input_only;
        let r = ui.add(egui::Button::selectable(on, tl!("Meter Input(s) Only")).shortcut_text(meter_input_key));
        app.auto.add("mixer.menu.meterInputOnly", r.rect, "Meter Input(s) Only");
        if r.clicked() {
            app.ui.mixer_meter_input_only = !on;
        }
    });
    if show_hide {
        let mut open = true;
        let mut close = false;
        egui::Window::new(tl!("Show/Hide Tracks")).id(egui::Id::unique("mixer-show-hide")).collapsible(false).resizable(false).open(&mut open).show(
            ui.ctx(),
            |ui| {
                for id in seq.audio_tracks.iter().chain(&seq.submix_tracks).map(|t| t.id) {
                    let label = strip_label(seq, id);
                    let name = seq.mix_track(id).map(|t| t.name.clone()).unwrap_or_default();
                    let mut shown = !app.ui.mixer_hidden.contains(&id.0);
                    let r = ui.checkbox(&mut shown, format!("{label}  {name}"));
                    app.auto.add(&format!("mixer.showHide.{label}"), r.rect, &format!("Show {label}"));
                    if r.changed() {
                        if shown {
                            app.ui.mixer_hidden.retain(|h| *h != id.0);
                        } else if !app.ui.mixer_hidden.contains(&id.0) {
                            app.ui.mixer_hidden.push(id.0);
                        }
                    }
                }
                ui.horizontal(|ui| {
                    let r = ui.button(tl!("Show All"));
                    app.auto.add("mixer.showHide.all", r.rect, "Show All");
                    if r.clicked() {
                        app.ui.mixer_hidden.clear();
                    }
                    let r = ui.button(tl!("OK"));
                    app.auto.add("mixer.showHide.ok", r.rect, "OK");
                    if r.clicked() {
                        close = true;
                    }
                });
            },
        );
        show_hide = open && !close;
    }
    ui.data_mut(|d| d.insert_temp(show_hide_id, show_hide));
    let strips: Vec<TrackId> = seq.strip_ids().into_iter().filter(|id| !app.ui.mixer_hidden.contains(&id.0)).collect();
    let x0 = body.min.x + 18.0;
    let total = strips.len() as f32 * (STRIP_W + 2.0);
    let avail = body.max.x - x0 - 2.0;
    let (off, sb_h) = strip_scroll(app, ui, body, x0, total, avail, "mixer");
    // strips never get shorter than their controls plus a usable fader: scroll vertically instead
    let need = 4.0 + if app.ui.mixer_fx_open { 10.0 * SLOT_H + 10.0 } else { 0.0 } + 112.0 + 26.0 + 24.0 + 6.0 + 170.0 + 42.0;
    let clip = Rect::from_min_max(pos2(x0, body.min.y), pos2(body.max.x - 8.0, body.max.y - sb_h));
    let voff_id = egui::Id::unique("mixer-vscroll");
    let max_voff = (need - (clip.height() - 4.0)).max(0.0);
    let mut voff: f32 = ui.data(|d| d.get_temp(voff_id)).unwrap_or(0.0);
    if ui.rect_contains_pointer(body) && !ui.input(|i| i.modifiers.shift) {
        voff -= ui.input(|i| i.smooth_scroll_delta.y);
    }
    voff = voff.clamp(0.0, max_voff);
    if max_voff > 0.0 {
        let bar = Rect::from_min_max(pos2(body.max.x - 7.0, clip.min.y + 2.0), pos2(body.max.x - 2.0, clip.max.y - 2.0));
        ui.painter().rect_filled(bar, 3.0, t.field_bg);
        let kh = (bar.height() * clip.height() / (need + 4.0)).max(20.0);
        let ky = bar.min.y + (bar.height() - kh) * voff / max_voff;
        let knob = Rect::from_min_size(pos2(bar.min.x, ky), vec2(bar.width(), kh));
        let kr = ui.interact(knob, egui::Id::unique("mixer-vscroll-knob"), Sense::drag());
        ui.painter().rect_filled(knob, 3.0, if kr.dragged() { t.accent } else { t.fader_knob });
        if kr.dragged() {
            voff = (voff + kr.drag_delta().y * (need + 4.0) / bar.height()).clamp(0.0, max_voff);
        }
        app.auto.add("mixer.vscroll", knob, "Scroll strips vertically");
    }
    ui.data_mut(|d| d.insert_temp(voff_id, voff));
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(clip));
    cui.set_clip_rect(clip.intersect(ui.clip_rect()));
    for (i, id) in strips.iter().enumerate() {
        let sx = x0 + i as f32 * (STRIP_W + 2.0) - off;
        if sx + STRIP_W < clip.min.x || sx > clip.max.x {
            continue;
        }
        let sr = Rect::from_min_size(pos2(sx, clip.min.y + 2.0 - voff), vec2(STRIP_W, (clip.height() - 4.0).max(need)));
        let is_track = seq.audio_tracks.iter().any(|t| t.id == *id && t.mixer.record_arm);
        let m = if app.ui.mixer_meter_input_only {
            // Meter Input(s) Only: armed tracks show the recording input; other meters are idle
            if is_track { meters.get(&INPUT_METER).cloned().unwrap_or_default() } else { Vec::new() }
        } else {
            meters.get(&id.0).cloned().unwrap_or_default()
        };
        strip(app, &mut cui, &mut cx, *id, sr, &m);
    }
    transport(app, ui, footer, &mut cx);
    let acts = std::mem::take(&mut cx.acts);
    run_actions(app, &ui.ctx().clone(), acts);
}

/// Horizontal scrolling of a row of strips `total` wide shown in `avail` from `x0`: the wheel (and
/// Shift + wheel) over `body`, and a knob along its bottom edge (`<key>.scroll`). Returns the offset
/// and the height the scrollbar takes (0 when everything fits).
fn strip_scroll(app: &mut FilmcraftApp, ui: &egui::Ui, body: Rect, x0: f32, total: f32, avail: f32, key: &str) -> (f32, f32) {
    let t = app.tokens;
    let max_off = (total - avail).max(0.0);
    let off_id = egui::Id::unique(format!("{key}-hscroll"));
    let mut off: f32 = ui.data(|d| d.get_temp(off_id)).unwrap_or(0.0);
    if ui.rect_contains_pointer(body) {
        let sd = ui.input(|i| i.smooth_scroll_delta);
        off -= sd.x + if ui.input(|i| i.modifiers.shift) { sd.y } else { 0.0 };
    }
    off = off.clamp(0.0, max_off);
    if max_off > 0.0 {
        let bar = Rect::from_min_max(pos2(x0, body.max.y - 10.0), pos2(body.max.x - 4.0, body.max.y - 2.0));
        ui.painter().rect_filled(bar, 4.0, t.field_bg);
        let kw = (bar.width() * avail / total).max(20.0);
        let kx = bar.min.x + (bar.width() - kw) * off / max_off;
        let knob = Rect::from_min_size(pos2(kx, bar.min.y), vec2(kw, bar.height()));
        let kr = ui.interact(knob, egui::Id::unique(format!("{key}-hscroll-knob")), Sense::drag());
        ui.painter().rect_filled(knob, 4.0, if kr.dragged() { t.accent } else { t.fader_knob });
        if kr.dragged() {
            off = (off + kr.drag_delta().x * total / bar.width()).clamp(0.0, max_off);
        }
        app.auto.add(&format!("{key}.scroll"), knob, "Scroll strips");
    }
    ui.data_mut(|d| d.insert_temp(off_id, off));
    (off, if max_off > 0.0 { 12.0 } else { 0.0 })
}

fn run_actions(app: &mut FilmcraftApp, ctx: &egui::Context, acts: Vec<(String, Value)>) {
    for (id, p) in acts {
        let r = if filmcraft_engine::find_command(&id).is_some() {
            app.session.execute(&id, p).map(|_| ()).map_err(|e| e.to_string())
        } else {
            crate::menus::invoke(app, ctx, &id, p).map(|_| ())
        };
        if let Err(e) = r {
            app.ui.status = e;
        }
    }
}

/// The effect and send slots at the top of a mixer strip: their popups (bypass, post-fader,
/// level, routing, submixes) and the double-click that opens the effect editor. Returns the
/// `y` below them.
#[allow(clippy::too_many_arguments)]
fn mixer_slots(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, id: TrackId, x: f32, w: f32, mut y: f32) -> f32 {
    let t = cx.t;
    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|c| c.into_owned()) else { return y };
    let label = strip_label(seq, id);
    let ap = format!("mixer.{label}");
    let is_master = id == MASTER_STRIP;
    let sid = json!(id.0);
    // ---- effect and send slots
    if app.ui.mixer_fx_open {
        let mut open_editor = None;
        for k in 0..filmcraft_project::mixer::MAX_INSERTS {
            let r = Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, SLOT_H - 2.0));
            let fx = tr.effects.get(k);
            let text = match fx {
                Some(e) => format!("{}{}", if e.post_fader { "> " } else { "" }, e.def().map(|d| d.name).unwrap_or(&e.effect)),
                None => String::new(),
            };
            let resp = slot_box(ui, r, &text, fx.is_some(), fx.is_some_and(|e| !e.enabled), &t, egui::Id::unique((&ap, "fx", k)));
            app.auto.add(&format!("{ap}.fx.{k}"), r, &if text.is_empty() { format!("Effect slot {}", k + 1) } else { text.clone() });
            let can_add = fx.is_none() && k == tr.effects.len();
            egui::Popup::menu(&resp).show(|ui| {
                ui.set_min_width(180.0);
                match fx {
                    Some(e) => {
                        if crate::panels::audio_fx_editor::can_edit_insert(&e.effect) {
                            let r0 = ui.button(tl!("Edit…"));
                            app.auto.add(&format!("{ap}.fx.{k}.edit"), r0.rect, "Edit…");
                            if r0.clicked() {
                                open_editor = Some(crate::panels::audio_fx_editor::FxTarget::Insert { strip: id.0, slot: k });
                            }
                            ui.separator();
                        }
                        let on = e.enabled;
                        let r1 = ui.selectable_label(!on, tl!("Bypass"));
                        app.auto.add(&format!("{ap}.fx.{k}.bypass"), r1.rect, "Bypass");
                        if r1.clicked() {
                            cx.cmd("mixer.setInsert", json!({"strip": sid, "slot": k, "enabled": !on}));
                        }
                        let r2 = ui.selectable_label(e.post_fader, tl!("Post-Fader"));
                        app.auto.add(&format!("{ap}.fx.{k}.postFader"), r2.rect, "Post-Fader");
                        if r2.clicked() {
                            cx.cmd("mixer.setInsert", json!({"strip": sid, "slot": k, "postFader": !e.post_fader}));
                        }
                        ui.separator();
                        let r3 = ui.button(tl!("Remove Effect"));
                        app.auto.add(&format!("{ap}.fx.{k}.remove"), r3.rect, "Remove Effect");
                        if r3.clicked() {
                            cx.cmd("mixer.removeInsert", json!({"strip": sid, "slot": k}));
                        }
                    }
                    None if can_add => {
                        // Premiere's effect-slot menu: one submenu per Audio Effects folder.
                        let fx = insert_effects();
                        let mut folders: Vec<&str> = Vec::new();
                        for d in &fx {
                            let f = d.category.get(1).copied().unwrap_or("");
                            if !folders.contains(&f) {
                                folders.push(f);
                            }
                        }
                        for folder in folders {
                            let items: Vec<_> = fx.iter().filter(|d| d.category.get(1).copied().unwrap_or("") == folder).collect();
                            let mut add = |ui: &mut egui::Ui| {
                                for d in &items {
                                    let r = ui.button(d.name);
                                    app.auto.add(&format!("{ap}.fx.{k}.{}", d.id), r.rect, d.name);
                                    if r.clicked() {
                                        cx.cmd("mixer.addInsert", json!({"strip": sid, "effect": d.id}));
                                        ui.close();
                                    }
                                }
                            };
                            if folder.is_empty() {
                                add(ui);
                            } else {
                                let mr = ui.menu_button(folder, |ui| add(ui));
                                app.auto.add(&format!("{ap}.fx.{k}.folder.{folder}"), mr.response.rect, folder);
                            }
                        }
                    }
                    None => {
                        ui.label(tl!("Fill the slots above first"));
                    }
                }
            });
            if resp.double_clicked()
                && let Some(e) = fx
                && crate::panels::audio_fx_editor::can_edit_insert(&e.effect)
            {
                open_editor = Some(crate::panels::audio_fx_editor::FxTarget::Insert { strip: id.0, slot: k });
            }
            y += SLOT_H;
        }
        if let Some(target) = open_editor {
            crate::panels::audio_fx_editor::open(app, target);
        }
        y += 4.0;
        for k in 0..filmcraft_project::mixer::MAX_SENDS {
            let r = Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, SLOT_H - 2.0));
            let snd = tr.mixer.sends.get(k);
            let text = match snd {
                Some(s) => format!("{}{} {}", if s.pre_fader { tl!("pre ") } else { "" }, strip_label(seq, s.target), db_text(s.level_db)),
                None => String::new(),
            };
            if is_master {
                y += SLOT_H;
                continue;
            }
            let resp = slot_box(ui, r, &text, snd.is_some(), snd.is_some_and(|s| s.muted), &t, egui::Id::unique((&ap, "send", k)));
            app.auto.add(&format!("{ap}.send.{k}"), r, &if text.is_empty() { format!("Send slot {}", k + 1) } else { text.clone() });
            let can_add = snd.is_none() && k == tr.mixer.sends.len();
            let tg = targets(seq, id);
            egui::Popup::menu(&resp).show(|ui| {
                ui.set_min_width(180.0);
                match snd {
                    Some(s) => {
                        let mut lvl = s.level_db;
                        let sl = ui.add(egui::Slider::new(&mut lvl, FADER_MIN_DB..=FADER_MAX_DB).text("dB"));
                        app.auto.add(&format!("{ap}.send.{k}.level"), sl.rect, "Send level");
                        if sl.changed() {
                            cx.cmd("mixer.setSend", json!({"strip": sid, "send": k, "levelDb": lvl}));
                        }
                        let r1 = ui.selectable_label(s.pre_fader, tl!("Pre-Fader"));
                        app.auto.add(&format!("{ap}.send.{k}.preFader"), r1.rect, "Pre-Fader");
                        if r1.clicked() {
                            cx.cmd("mixer.setSend", json!({"strip": sid, "send": k, "preFader": !s.pre_fader}));
                        }
                        let r2 = ui.selectable_label(s.muted, tl!("Mute Send"));
                        app.auto.add(&format!("{ap}.send.{k}.mute"), r2.rect, "Mute Send");
                        if r2.clicked() {
                            cx.cmd("mixer.setSend", json!({"strip": sid, "send": k, "muted": !s.muted}));
                        }
                        ui.separator();
                        let r3 = ui.button(tl!("Remove Send"));
                        app.auto.add(&format!("{ap}.send.{k}.remove"), r3.rect, "Remove Send");
                        if r3.clicked() {
                            cx.cmd("mixer.removeSend", json!({"strip": sid, "send": k}));
                        }
                    }
                    None if can_add => {
                        for s in &tg {
                            let lbl = format!("{} ({})", strip_label(seq, s.id), s.name);
                            let r = ui.button(&lbl);
                            app.auto.add(&format!("{ap}.send.{k}.{}", strip_label(seq, s.id)), r.rect, &lbl);
                            if r.clicked() {
                                cx.cmd("mixer.addSend", json!({"strip": sid, "target": s.id.0}));
                            }
                        }
                        if seq.submix_tracks.iter().all(|s| s.id != id) {
                            let r = ui.button(tl!("New Submix"));
                            app.auto.add(&format!("{ap}.send.{k}.newSubmix"), r.rect, "New Submix");
                            if r.clicked() {
                                let n = seq.submix_tracks.len();
                                cx.cmd("mixer.addSubmix", json!({}));
                                cx.cmd("mixer.addSend", json!({"strip": sid, "target": format!("S{}", n + 1)}));
                            }
                        }
                    }
                    None => {
                        ui.label(tl!("Fill the slots above first"));
                    }
                }
            });
            y += SLOT_H;
        }
        y += 6.0;
    }

    y
}

/// Draw one mixer strip. A missing track is a no-op; automation ids use `mixer.<label>`; the master strip has `MASTER_STRIP` handling.
fn strip(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, id: TrackId, sr: Rect, meter: &[[f32; 2]]) {
    let t = cx.t;
    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|c| c.into_owned()) else { return };
    let label = strip_label(seq, id);
    let ap = format!("mixer.{label}");
    let is_master = id == MASTER_STRIP;
    let sid = json!(id.0);
    paint_strip_plate(ui.painter(), sr, id.0, &t);
    let x = sr.min.x;
    let w = sr.width();
    let mut y = sr.min.y + 4.0;

    y = mixer_slots(app, ui, cx, id, x, w, y);

    // ---- input / output
    if !is_master {
        let ir = Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, 20.0));
        let iresp = crate::widgets::dropdown_text(ui, ir, crate::i18n::t(tr.mixer.input_map.label()), &t, egui::Id::unique((&ap, "input")));
        app.auto.add(&format!("{ap}.input"), ir, "Input channel mapping");
        egui::Popup::menu(&iresp).show(|ui| {
            for m in InputMap::ALL {
                let r = ui.selectable_label(m == tr.mixer.input_map, crate::i18n::t(m.label()));
                app.auto.add(&format!("{ap}.input.{}", m.label()), r.rect, m.label());
                if r.clicked() {
                    cx.cmd("mixer.setStrip", json!({"strip": sid, "inputMap": m.label()}));
                }
            }
        });
        y += 24.0;
        let or = Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, 20.0));
        let out_label =
            tr.mixer.output.map(|o| seq.mix_track(o).map(|s| s.name.clone()).unwrap_or_else(|| tl!("Mix").into())).unwrap_or_else(|| tl!("Mix").into());
        let oresp = crate::widgets::dropdown_text(ui, or, &out_label, &t, egui::Id::unique((&ap, "output")));
        app.auto.add(&format!("{ap}.output"), or, "Track output assignment");
        let tg = targets(seq, id);
        egui::Popup::menu(&oresp).show(|ui| {
            let r = ui.selectable_label(tr.mixer.output.is_none(), tl!("Mix"));
            app.auto.add(&format!("{ap}.output.Mix"), r.rect, "Mix");
            if r.clicked() {
                cx.cmd("mixer.setStrip", json!({"strip": sid, "output": "Mix"}));
            }
            for s in &tg {
                let r = ui.selectable_label(tr.mixer.output == Some(s.id), &s.name);
                app.auto.add(&format!("{ap}.output.{}", strip_label(seq, s.id)), r.rect, &s.name);
                if r.clicked() {
                    cx.cmd("mixer.setStrip", json!({"strip": sid, "output": s.id.0}));
                }
            }
        });
        y += 26.0;
        if seq.pans_51(id) {
            pan51_panner(app, ui, cx, &tr, &ap, &sid, Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, 62.0)));
            y += 62.0;
        } else {
            pan_knob(app, ui, cx, id, sr, y);
            y += 62.0;
        }
    } else {
        y += 112.0;
    }

    // ---- automation mode
    let mr = Rect::from_min_size(pos2(x + 4.0, y), vec2(w - 8.0, 20.0));
    let mode = tr.mixer.mode;
    let mresp = crate::widgets::dropdown_text(ui, mr, crate::i18n::t(mode.label()), &t, egui::Id::unique((&ap, "mode")));
    if cx.recording && mode.writes() {
        ui.painter().rect_stroke(mr, 4.0, Stroke::new(1.0, RED), StrokeKind::Inside);
    }
    app.auto.add(&format!("{ap}.mode"), mr, &format!("Automation mode: {}", mode.label()));
    egui::Popup::menu(&mresp).show(|ui| {
        for m in AutomationMode::ALL {
            let r = ui.selectable_label(m == mode, crate::i18n::t(m.label()));
            app.auto.add(&format!("{ap}.mode.{}", m.label()), r.rect, m.label());
            if r.clicked() {
                cx.cmd("mixer.setStrip", json!({"strip": sid, "mode": m.label()}));
            }
        }
    });
    y += 26.0;

    // ---- M / S / R
    if !is_master {
        let muted = shown(app, &tr, LANE_MUTE, cx.now) >= 0.5;
        let bw = 18.0;
        let bx = sr.center().x - bw * 1.5 - 6.0;
        let b = |i: f32| Rect::from_min_size(pos2(bx + i * (bw + 6.0), y), vec2(bw, 16.0));
        let m_r = crate::widgets::letter_toggle(ui, b(0.0), "M", muted, MUTE_ON, &t, egui::Id::unique((&ap, "M")));
        app.auto.add(&format!("{ap}.mute"), b(0.0), "Mute Track");
        if m_r.clicked() {
            if cx.recording && mode.writes() {
                let v = if muted { 0.0 } else { 1.0 };
                cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_MUTE, "value": v, "time": cx.now.0}));
                cx.cmd("mixer.release", json!({"strip": sid, "lane": LANE_MUTE, "time": cx.now.0}));
            } else {
                cx.cmd("mixer.setStrip", json!({"strip": sid, "muted": !tr.muted}));
            }
        }
        let s_r = crate::widgets::letter_toggle(ui, b(1.0), "S", tr.solo, SOLO_ON, &t, egui::Id::unique((&ap, "S")));
        app.auto.add(&format!("{ap}.solo"), b(1.0), "Solo Track");
        if s_r.clicked() {
            cx.cmd("mixer.setStrip", json!({"strip": sid, "solo": !tr.solo}));
        }
        let is_sub = seq.submix_tracks.iter().any(|s| s.id == id);
        if is_sub {
            let r_r = crate::widgets::letter_toggle(ui, b(2.0), "◆", tr.mixer.solo_safe, Color32::from_gray(0xc8), &t, egui::Id::unique((&ap, "safe")))
                .on_hover_text(tl!("Solo safe"));
            app.auto.add(&format!("{ap}.soloSafe"), b(2.0), "Solo Safe");
            if r_r.clicked() {
                cx.cmd("mixer.setStrip", json!({"strip": sid, "soloSafe": !tr.mixer.solo_safe}));
            }
        } else {
            let r_r = crate::widgets::letter_toggle(ui, b(2.0), "R", tr.mixer.record_arm, RED, &t, egui::Id::unique((&ap, "R")))
                .on_hover_text(tl!("Enable track for recording"));
            app.auto.add(&format!("{ap}.record"), b(2.0), "Enable Track for Recording");
            if r_r.clicked() {
                cx.cmd("mixer.setStrip", json!({"strip": sid, "recordArm": !tr.mixer.record_arm}));
            }
        }
    }
    y += 24.0;

    // ---- fader + meters
    let name_h = 20.0;
    let value_h = 18.0;
    let area = Rect::from_min_max(pos2(x, y + 6.0), pos2(sr.max.x, sr.max.y - name_h - value_h - 4.0));
    if area.height() > 40.0 {
        let track = Rect::from_min_max(pos2(x + 33.0, area.min.y + 8.0), pos2(x + 37.0, area.max.y - 8.0));
        let ypos = |db: f64| track.max.y - db_to_pos(db) * track.height();
        let tall = track.height() > 150.0;
        // scale
        small_text(ui, pos2(x + 26.0, area.min.y - 2.0), Align2::RIGHT_CENTER, "dB", 9.0, t.text_dim);
        for d in SCALE.iter().copied().filter(|d| tall || [15.0, 0.0, -12.0, -30.0, -96.0].contains(d)) {
            let yy = ypos(d);
            let s = if d <= FADER_MIN_DB { "-∞".to_string() } else { format!("{}", d as i32) };
            small_text(ui, pos2(x + 26.0, yy), Align2::RIGHT_CENTER, &s, 9.0, t.text_dim);
            ui.painter().line_segment([pos2(x + 28.0, yy), pos2(x + 31.0, yy)], Stroke::new(1.0, t.text_faint));
        }
        let vol = shown(app, &tr, LANE_VOLUME, cx.now);
        let cap = fader_cap(track, ypos(vol));
        let fresp =
            ui.interact(cap.expand(3.0), egui::Id::unique((&ap, "fader")), Sense::click_and_drag()).on_hover_text(tl!("Volume (drag; double-click: 0 dB)"));
        let held = app.session.previews.live.get(id, LANE_VOLUME).is_some();
        paint_fader(ui.painter(), track, cap, t.accent, fresp.hovered() || fresp.dragged() || held);
        app.auto.add(&format!("{ap}.fader"), cap, &format!("Volume {}", db_text(vol)));
        if fresp.dragged() {
            let dy = fresp.drag_delta().y;
            if dy != 0.0 {
                let fine = if ui.input(|i| i.modifiers.command) { 0.1 } else { 1.0 };
                let nv = pos_to_db(db_to_pos(vol) - dy * fine / track.height());
                cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_VOLUME, "value": nv, "time": cx.now.0}));
            } else if fresp.drag_started() {
                cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_VOLUME, "value": vol, "time": cx.now.0}));
            }
        }
        if fresp.drag_stopped() {
            cx.cmd("mixer.release", json!({"strip": sid, "lane": LANE_VOLUME, "time": cx.now.0}));
        }
        if fresp.double_clicked() {
            cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_VOLUME, "value": 0.0}));
        }
        // meters with their own scale (0 … −54 dB)
        let nch = filmcraft_render::mixer::width_of(tr.channels);
        let mrect = Rect::from_min_max(pos2(x + 46.0, area.min.y), pos2(x + 70.0, area.max.y));
        let nshow = if meter.is_empty() { nch } else { meter.len() };
        draw_meters(ui, mrect, meter, nshow, &t);
        app.auto.add(&format!("{ap}.meter"), mrect, &format!("Meter {} dB", meter_text(meter, nshow)));
        let bar_top = mrect.min.y + 6.0;
        let bar_h = mrect.height() - 6.0;
        let mut d = 0;
        let step = if tall { 6 } else { 18 };
        while d >= -54 {
            let yy = bar_top + bar_h * (-d as f32 / 60.0);
            small_text(ui, pos2(x + 91.0, yy), Align2::RIGHT_CENTER, &format!("{d}"), 8.5, t.text_dim);
            ui.painter().line_segment([pos2(x + 71.0, yy), pos2(x + 74.0, yy)], Stroke::new(1.0, t.text_faint));
            d -= step;
        }
        small_text(ui, pos2(x + 91.0, mrect.max.y + 6.0), Align2::RIGHT_CENTER, "dB", 8.5, t.text_dim);
        // fader value (hot text)
        let vr = Rect::from_min_size(pos2(x + 4.0, sr.max.y - name_h - value_h), vec2(56.0, value_h));
        let mut vui = ui.new_child(egui::UiBuilder::new().max_rect(vr));
        let (vresp, nv) = crate::widgets::hot_number(
            &mut vui,
            tl!("Volume"),
            egui::Id::unique((&ap, "value")),
            vol.max(-96.0),
            HotNumberOptions::new(0.1, (FADER_MIN_DB, FADER_MAX_DB), 1, "", &t),
        );
        app.auto.add(&format!("{ap}.value"), vresp.rect, &db_text(vol));
        if let Some(v) = nv {
            cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_VOLUME, "value": v}));
        }
    }
    // ---- name
    // the name sits in a recessed label well between the bottom screws
    let nr = Rect::from_min_max(pos2(x + 15.0, sr.max.y - name_h), pos2(sr.max.x - 15.0, sr.max.y - 2.0));
    crate::metal::well(ui.painter(), nr, 3, t.meter_bg);
    if is_master {
        small_text(ui, nr.center(), Align2::CENTER_CENTER, tl!("Mix"), 12.0, t.text);
    } else {
        small_text(ui, pos2(nr.min.x + 4.0, nr.center().y), Align2::LEFT_CENTER, &label, 11.5, t.accent);
        crate::widgets::elided_text(
            ui.painter(),
            pos2(nr.min.x + 26.0, nr.center().y),
            Align2::LEFT_CENTER,
            &tr.name,
            Tokens::ui(11.5),
            t.text,
            nr.max.x - 3.0 - (nr.min.x + 26.0),
        );
    }
    app.auto.add(&format!("{ap}.name"), nr, &tr.name);
}

/// The pan knob under a strip's output row: drag to pan (heard live), double-click to centre,
/// with the numeric pan value below it.
fn pan_knob(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, id: TrackId, sr: Rect, y: f32) {
    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|c| c.into_owned()) else { return };
    let label = strip_label(seq, id);
    let ap = format!("mixer.{label}");
    let sid = json!(id.0);
    let t = cx.t;
    // ---- pan knob
    let pan = shown(app, &tr, LANE_PAN, cx.now);
    let kc = pos2(sr.center().x, y + 20.0);
    let kr = Rect::from_center_size(kc, vec2(46.0, 46.0));
    let kresp = ui.interact(kr, egui::Id::unique((&ap, "pan")), Sense::click_and_drag()).on_hover_text(tl!("Pan / balance (drag; double-click: centre)"));
    paint_knob(ui.painter(), kc, 14.0, pan, t.accent, kresp.hovered() || kresp.dragged(), &t);
    small_text(ui, pos2(kc.x - 22.0, kc.y + 17.0), Align2::CENTER_CENTER, "L", 11.0, t.hot_text);
    small_text(ui, pos2(kc.x + 22.0, kc.y + 17.0), Align2::CENTER_CENTER, "R", 11.0, t.hot_text);
    app.auto.add(&format!("{ap}.pan"), kr, "Pan");
    if kresp.dragged() {
        let d = kresp.drag_delta();
        let np = (pan + (d.x - d.y) as f64).clamp(-100.0, 100.0);
        if np != pan {
            cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_PAN, "value": np, "time": cx.now.0}));
        }
    }
    if kresp.drag_stopped() {
        cx.cmd("mixer.release", json!({"strip": sid, "lane": LANE_PAN, "time": cx.now.0}));
    }
    if kresp.double_clicked() {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN, "value": 0.0}));
    }
    let vr = Rect::from_center_size(pos2(kc.x, y + 48.0), vec2(56.0, 16.0));
    let mut vui = ui.new_child(egui::UiBuilder::new().max_rect(vr).layout(egui::Layout::top_down(egui::Align::Center)));
    let (vresp, nv) =
        crate::widgets::hot_number(&mut vui, tl!("Pan"), egui::Id::unique((&ap, "panValue")), pan, HotNumberOptions::new(1.0, (-100.0, 100.0), 1, "", &t));
    app.auto.add(&format!("{ap}.panValue"), vresp.rect, &format!("{pan:.1}"));
    if let Some(v) = nv {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN, "value": v}));
    }
}

/// The 5.1 panner: a puck in the listening square (x left … right, y rear … front; speakers drawn
/// at L, C, R, Ls, Rs), and the Center % and LFE values. Drags are `mixer.touch` / `mixer.release`
/// on the `pan51.x` / `pan51.y` lanes, so they are heard live and recorded like the pan knob.
fn pan51_panner(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, tr: &Track, ap: &str, sid: &Value, r: Rect) {
    let t = cx.t;
    let px = shown(app, tr, LANE_PAN51_X, cx.now);
    let py = shown(app, tr, LANE_PAN51_Y, cx.now);
    let sq = Rect::from_min_size(pos2(r.min.x, r.min.y), vec2(46.0, 46.0));
    let resp =
        ui.interact(sq, egui::Id::unique((ap, "pan51")), Sense::click_and_drag()).on_hover_text(tl!("5.1 panner (drag the puck; double-click: front centre)"));
    let p = ui.painter();
    p.rect_filled(sq, 3.0, t.panner_bg);
    p.rect_stroke(sq, 3.0, Stroke::new(1.0, if resp.hovered() || resp.dragged() { t.tab_text_active } else { t.panner_border }), StrokeKind::Inside);
    let inner = sq.shrink(5.0);
    let to_pos =
        |x: f64, y: f64| pos2(inner.center().x + (x / 100.0) as f32 * inner.width() / 2.0, inner.center().y - (y / 100.0) as f32 * inner.height() / 2.0);
    // speakers
    for (x, y) in [(-100.0, 100.0), (0.0, 100.0), (100.0, 100.0), (-100.0, -100.0), (100.0, -100.0)] {
        p.rect_filled(Rect::from_center_size(to_pos(x, y), vec2(4.0, 4.0)), 1.0, t.panner_speaker);
    }
    let puck = to_pos(px, py);
    p.circle_filled(puck, 4.0, if resp.dragged() { t.accent } else { t.hot_text });
    app.auto.add(&format!("{ap}.pan51"), sq, &format!("5.1 panner x {px:.0} y {py:.0}"));
    if resp.dragged() {
        let d = resp.drag_delta();
        let nx = (px + (d.x / (inner.width() / 2.0) * 100.0) as f64).clamp(-100.0, 100.0);
        let ny = (py - (d.y / (inner.height() / 2.0) * 100.0) as f64).clamp(-100.0, 100.0);
        if nx != px || resp.drag_started() {
            cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_PAN51_X, "value": nx, "time": cx.now.0}));
        }
        if ny != py || resp.drag_started() {
            cx.cmd("mixer.touch", json!({"strip": sid, "lane": LANE_PAN51_Y, "value": ny, "time": cx.now.0}));
        }
    }
    if resp.drag_stopped() {
        cx.cmd("mixer.release", json!({"strip": sid, "lane": LANE_PAN51_X, "time": cx.now.0}));
        cx.cmd("mixer.release", json!({"strip": sid, "lane": LANE_PAN51_Y, "time": cx.now.0}));
    }
    if resp.double_clicked() {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN51_X, "value": 0.0}));
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN51_Y, "value": 100.0}));
    }
    // Center % and LFE (hot numbers)
    let center = shown(app, tr, LANE_PAN51_CENTER, cx.now);
    let lfe = shown(app, tr, LANE_PAN51_LFE, cx.now);
    let col_x = sq.max.x + 4.0;
    small_text(ui, pos2(col_x, r.min.y + 6.0), Align2::LEFT_CENTER, tl!("Center"), 9.0, t.text_dim);
    let cr = Rect::from_min_size(pos2(col_x, r.min.y + 12.0), vec2(r.max.x - col_x, 14.0));
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(cr));
    let (cresp, nc) = crate::widgets::hot_number(
        &mut cui,
        tl!("Center"),
        egui::Id::unique((ap, "pan51.center")),
        center,
        HotNumberOptions::new(1.0, (0.0, 100.0), 0, "%", &t),
    );
    app.auto.add(&format!("{ap}.pan51.center"), cresp.rect, &format!("Center {center:.0} %"));
    if let Some(v) = nc {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN51_CENTER, "value": v}));
    }
    small_text(ui, pos2(col_x, r.min.y + 32.0), Align2::LEFT_CENTER, "LFE", 9.0, t.text_dim);
    let lr = Rect::from_min_size(pos2(col_x, r.min.y + 38.0), vec2(r.max.x - col_x, 14.0));
    let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(lr));
    let (lresp, nl) = crate::widgets::hot_number(
        &mut lui,
        "LFE",
        egui::Id::unique((ap, "pan51.lfe")),
        lfe.max(FADER_MIN_DB),
        HotNumberOptions::new(0.5, (FADER_MIN_DB, FADER_MAX_DB), 1, "", &t),
    );
    app.auto.add(&format!("{ap}.pan51.lfe"), lresp.rect, &format!("LFE {}", db_text(lfe)));
    if let Some(v) = nl {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN51_LFE, "value": v}));
    }
}

fn transport(app: &mut FilmcraftApp, ui: &mut egui::Ui, row: Rect, cx: &mut Ctx) {
    let t = cx.t;
    let seq = cx.seq;
    ui.painter().line_segment([pos2(row.min.x, row.min.y + 0.5), pos2(row.max.x, row.min.y + 0.5)], Stroke::new(1.0, t.separator));
    let tc = format_time(cx.now, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    ui.painter().text(pos2(row.min.x + 12.0, row.center().y), Align2::LEFT_CENTER, tc, Tokens::mono(13.0), t.timecode);
    let dur = format_time(seq.duration(), seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    ui.painter().text(pos2(row.max.x - 12.0, row.center().y), Align2::RIGHT_CENTER, dur, Tokens::mono(12.0), t.text_dim);
    let playing = app.playback.playing;
    let buttons: [(Icon, &str, &str); 6] = [
        (Icon::GoToIn, "markers.goToIn", tl!("Go to In Point")),
        (Icon::GoToOut, "markers.goToOut", tl!("Go to Out Point")),
        (if playing { Icon::Pause } else { Icon::Play }, "playback.toggle", tl!("Play-Stop Toggle (Space)")),
        (Icon::Play, "playback.inToOut", tl!("Play In to Out")),
        (Icon::Loop, "playback.loop", tl!("Loop")),
        (Icon::Mic, "voiceover.recordToggle", tl!("Record (voice-over on the record-enabled track)")),
    ];
    let bw = 30.0;
    let mut x = row.center().x - bw * buttons.len() as f32 / 2.0;
    for (icon, cmd, tip) in buttons {
        let r = Rect::from_min_size(pos2(x, row.min.y + 4.0), vec2(bw - 2.0, 26.0));
        let resp = ui.interact(r, egui::Id::unique(("mixer-transport", cmd)), Sense::click()).on_hover_text(tip);
        app.auto.add(&format!("mixer.transport.{cmd}"), r, tip);
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, t.hover);
        }
        let on = cmd == "playback.loop" && app.playback.looping;
        let col = if on {
            t.accent
        } else if resp.hovered() {
            t.tab_text_active
        } else {
            t.icon
        };
        if cmd == "voiceover.recordToggle" {
            let on = app.session.voiceover.recording();
            ui.painter().circle_filled(r.center(), 6.0, if on { RED } else { RED.gamma_multiply(0.55) });
        } else {
            icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(14.0, 14.0)), icon, col);
            if cmd == "playback.inToOut" {
                // braces around the play triangle
                let c = r.center();
                for s in [-1.0f32, 1.0] {
                    ui.painter().line_segment([pos2(c.x + s * 10.0, c.y - 6.0), pos2(c.x + s * 10.0, c.y + 6.0)], Stroke::new(1.5, col));
                }
            }
        }
        if resp.clicked() {
            cx.cmd(cmd, json!({}));
        }
        x += bw;
    }
}

// ------------------------------------------------------------------------------------- clip mixer

/// Audio Clip Mixer: one strip per audio track, controlling the clip under the playhead (clip
/// Volume and Panner). With the keyframe button on, changes add keyframes at the playhead.
pub fn clip_mixer(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    // Keep the immutable project snapshot alive while UI commands mutate the session.
    // Cloning a sequence here copies every clip and effect on every redraw.
    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        crate::dock::placeholder(ui, rect, &t, tl!("(no sequence)"));
        return;
    };
    let meters = poll_meters(app, ui);
    let now = app.session.playhead();
    let mut acts: Vec<(String, Value)> = Vec::new();
    let kf_id = egui::Id::unique("clip-mixer-keyframes");
    let mut write_kf: HashMap<u64, bool> = ui.data(|d| d.get_temp(kf_id)).unwrap_or_default();
    // Like Premiere, the strips narrow so that every track fits the panel; below the narrowest
    // usable strip the row scrolls instead, so no track is out of reach (#1922).
    let x0 = rect.min.x + 6.0;
    let avail = rect.max.x - x0 - 2.0;
    let n = seq.audio_tracks.len();
    let sw = (avail / n.max(1) as f32 - 2.0).clamp(CLIP_STRIP_MIN_W, STRIP_W);
    let (off, sb_h) = strip_scroll(app, ui, rect, x0, n as f32 * (sw + 2.0), avail, "clipMixer");
    let view = Rect::from_min_max(pos2(x0, rect.min.y), pos2(rect.max.x - 2.0, rect.max.y - sb_h));
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(view));
    cui.set_clip_rect(view.intersect(ui.clip_rect()));
    let ui = &mut cui;
    for (i, tr) in seq.audio_tracks.iter().enumerate() {
        let x = x0 + i as f32 * (sw + 2.0) - off;
        if x + sw < view.min.x || x > view.max.x {
            continue;
        }
        let sr = Rect::from_min_max(pos2(x, rect.min.y + 4.0), pos2(x + sw, view.max.y - 4.0));
        let label = format!("A{}", i + 1);
        let ap = format!("clipMixer.{label}");
        paint_strip_plate(ui.painter(), sr, tr.id.0, &t);
        let clip = tr.item_at(now).filter(|c| c.enabled);
        let active = clip.is_some();
        let dimc = |c: Color32| if active { c } else { c.gamma_multiply(0.4) };
        let mt = clip.map(|c| c.source_time_at(now));
        let vol = clip.and_then(|c| c.effect("volume")).map(|e| e.f64_at("level", mt.unwrap_or_default())).unwrap_or(0.0);
        let pan = clip.and_then(|c| c.effect("panner")).map(|e| e.f64_at("balance", mt.unwrap_or_default())).unwrap_or(0.0);
        let kf = *write_kf.get(&tr.id.0).unwrap_or(&false);
        // during an automation pass, moves are live gestures (recorded in Latch / Touch / Write)
        let gestures = app.session.mixrec.active();
        let lane_of = |effect: &str| if effect == "panner" { "pan" } else { "volume" };
        let set = |acts: &mut Vec<(String, Value)>, effect: &str, param: &str, v: f64, begin: bool| {
            if gestures {
                acts.push(("clipMixer.touch".into(), json!({"track": tr.id.0, "lane": lane_of(effect), "value": v, "time": now.0})));
            } else if let Some(c) = clip {
                acts.push(("clipMixer.set".into(), json!({"clip": c.id.0, "effect": effect, "param": param, "value": v, "keyframe": kf, "begin": begin})));
            }
        };
        let release = |acts: &mut Vec<(String, Value)>, effect: &str| {
            if gestures {
                acts.push(("clipMixer.release".into(), json!({"track": tr.id.0, "lane": lane_of(effect), "time": now.0})));
            }
        };
        let live = &app.session.previews.live;
        let vol = live.get(tr.id, filmcraft_render::audio::CLIP_LANE_VOLUME).map(|o| o.value).unwrap_or(vol);
        let pan = live.get(tr.id, filmcraft_render::audio::CLIP_LANE_PAN).map(|o| o.value).unwrap_or(pan);
        // pan knob
        let kc = pos2(sr.center().x, sr.min.y + 36.0);
        let kr = Rect::from_center_size(kc, vec2(30.0, 30.0));
        let kresp = ui.interact(kr, egui::Id::unique((&ap, "pan")), Sense::click_and_drag());
        paint_knob(ui.painter(), kc, 11.0, pan, dimc(t.accent), kresp.hovered() || kresp.dragged(), &t);
        small_text(ui, pos2(kc.x - 18.0, kc.y + 16.0), Align2::CENTER_CENTER, "L", 11.0, dimc(t.hot_text));
        small_text(ui, pos2(kc.x + 18.0, kc.y + 16.0), Align2::CENTER_CENTER, "R", 11.0, dimc(t.hot_text));
        small_text(ui, pos2(kc.x, kc.y + 26.0), Align2::CENTER_CENTER, &format!("{pan:.1}"), 11.5, dimc(t.hot_text));
        app.auto.add(&format!("{ap}.pan"), kr, "Clip pan");
        if kresp.dragged() && active {
            let d = kresp.drag_delta();
            set(&mut acts, "panner", "balance", (pan + (d.x - d.y) as f64).clamp(-100.0, 100.0), kresp.drag_started());
        }
        if kresp.drag_stopped() {
            release(&mut acts, "panner");
        }
        if kresp.double_clicked() {
            set(&mut acts, "panner", "balance", 0.0, true);
        }
        // automation mode (Clip Mixer)
        let mode = filmcraft_engine::mixer::clip_mode(&app.session, tr.id);
        let mdr = Rect::from_min_size(pos2(sr.min.x + 4.0, sr.min.y + 2.0), vec2(sr.width() - 8.0, 16.0));
        let mdresp = crate::widgets::dropdown_text(ui, mdr, crate::i18n::t(mode.label()), &t, egui::Id::unique((&ap, "mode")));
        app.auto.add(&format!("{ap}.mode"), mdr, &format!("Clip automation mode: {}", mode.label()));
        egui::Popup::menu(&mdresp).show(|ui| {
            for m in AutomationMode::ALL {
                let r = ui.selectable_label(m == mode, crate::i18n::t(m.label()));
                app.auto.add(&format!("{ap}.mode.{}", m.label()), r.rect, m.label());
                if r.clicked() {
                    acts.push(("clipMixer.setMode".into(), json!({"track": tr.id.0, "mode": m.label()})));
                }
            }
        });
        // M S ◇
        let y = sr.min.y + 72.0;
        let step = ((sr.width() - 6.0 - 18.0) / 2.0).min(24.0);
        let b = |k: f32| Rect::from_min_size(pos2(sr.center().x - step - 9.0 + k * step, y), vec2(18.0, 16.0));
        let mr = crate::widgets::letter_toggle(ui, b(0.0), "M", tr.muted, MUTE_ON, &t, egui::Id::unique((&ap, "M")));
        app.auto.add(&format!("{ap}.mute"), b(0.0), "Mute Track");
        if mr.clicked() {
            acts.push(("mixer.setStrip".into(), json!({"strip": tr.id.0, "muted": !tr.muted})));
        }
        let so = crate::widgets::letter_toggle(ui, b(1.0), "S", tr.solo, SOLO_ON, &t, egui::Id::unique((&ap, "S")));
        app.auto.add(&format!("{ap}.solo"), b(1.0), "Solo Track");
        if so.clicked() {
            acts.push(("mixer.setStrip".into(), json!({"strip": tr.id.0, "solo": !tr.solo})));
        }
        let kresp = crate::widgets::icon_toggle(ui, b(2.0), Icon::Keyframe, kf, &t, egui::Id::unique((&ap, "kf")), Some(t.accent))
            .on_hover_text(tl!("Write keyframes"));
        app.auto.add(&format!("{ap}.keyframe"), b(2.0), "Write Keyframes");
        if kresp.clicked() {
            write_kf.insert(tr.id.0, !kf);
        }
        // fader + meter
        let area = Rect::from_min_max(pos2(sr.min.x, y + 30.0), pos2(sr.max.x, sr.max.y - 46.0));
        if area.height() > 40.0 {
            let track = Rect::from_min_max(pos2(sr.min.x + 33.0, area.min.y + 8.0), pos2(sr.min.x + 37.0, area.max.y - 8.0));
            let ypos = |db: f64| track.max.y - db_to_pos(db) * track.height();
            for d in SCALE {
                let s = if d <= FADER_MIN_DB { "-∞".to_string() } else { format!("{}", d as i32) };
                small_text(ui, pos2(sr.min.x + 26.0, ypos(d)), Align2::RIGHT_CENTER, &s, 9.0, t.text_dim);
            }
            let cap = fader_cap(track, ypos(vol));
            let fresp = ui.interact(cap.expand(3.0), egui::Id::unique((&ap, "fader")), Sense::click_and_drag());
            paint_fader(ui.painter(), track, cap, dimc(t.accent), fresp.hovered() || fresp.dragged());
            app.auto.add(&format!("{ap}.fader"), cap, &format!("Clip volume {}", db_text(vol)));
            if fresp.dragged() && active && fresp.drag_delta().y != 0.0 {
                set(&mut acts, "volume", "level", pos_to_db(db_to_pos(vol) - fresp.drag_delta().y / track.height()), fresp.drag_started());
            }
            if fresp.drag_stopped() {
                release(&mut acts, "volume");
            }
            if fresp.double_clicked() {
                set(&mut acts, "volume", "level", 0.0, true);
            }
            let mrect = Rect::from_min_max(pos2(sr.min.x + 46.0, area.min.y), pos2(sr.max.x - 6.0, area.max.y));
            let m = meters.get(&tr.id.0).cloned().unwrap_or_default();
            draw_meters(ui, mrect, &m, if m.is_empty() { filmcraft_render::mixer::width_of(tr.channels) } else { m.len() }, &t);
        }
        // dB readout: drag to scrub, click to type a value (clamped to the fader range), like the track mixer
        let vr = Rect::from_min_size(pos2(sr.min.x + 4.0, sr.max.y - 42.0), vec2(50.0, 16.0));
        let mut vui = ui.new_child(egui::UiBuilder::new().max_rect(vr));
        if !active {
            vui.set_opacity(0.4);
        }
        let (vresp, nv) = crate::widgets::hot_number(
            &mut vui,
            tl!("Volume"),
            egui::Id::unique((&ap, "value")),
            vol.max(-96.0),
            HotNumberOptions::new(0.1, (FADER_MIN_DB, FADER_MAX_DB), 1, "", &t),
        );
        app.auto.add(&format!("{ap}.value"), vresp.rect, &db_text(vol));
        if let (Some(v), true) = (nv, active) {
            set(&mut acts, "volume", "level", v, !vresp.dragged() || vresp.drag_started());
            if !vresp.dragged() {
                release(&mut acts, "volume");
            }
        }
        if vresp.drag_stopped() {
            release(&mut acts, "volume");
        }
        // the name in a recessed label well between the bottom screws
        let nr = Rect::from_min_max(pos2(sr.min.x + 15.0, sr.max.y - 20.0), pos2(sr.max.x - 15.0, sr.max.y - 2.0));
        crate::metal::well(ui.painter(), nr, 3, t.meter_bg);
        let name = ui.painter().with_clip_rect(nr.shrink2(vec2(2.0, 0.0)).intersect(ui.clip_rect()));
        name.text(pos2(nr.min.x + 4.0, nr.center().y), Align2::LEFT_CENTER, &label, Tokens::ui(11.5), t.accent);
        crate::widgets::elided_text(
            &name,
            pos2(nr.min.x + 26.0, nr.center().y),
            Align2::LEFT_CENTER,
            &tr.name,
            Tokens::ui(11.5),
            t.text,
            nr.max.x - 3.0 - (nr.min.x + 26.0),
        );
    }
    ui.data_mut(|d| d.insert_temp(kf_id, write_kf));
    run_actions(app, &ui.ctx().clone(), acts);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_well_and_inactive_clip_light_follow_theme() {
        for kind in [crate::theme::ThemeKind::Dark, crate::theme::ThemeKind::Medium, crate::theme::ThemeKind::Light] {
            let t = Tokens::for_kind(kind);
            let ctx = egui::Context::default();
            let area = Rect::from_min_size(pos2(20.0, 20.0), vec2(40.0, 100.0));
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| draw_meters(ui, area, &[[-90.0; 2]], 1, &t));
            out.textures_delta.clear();
            let rectangles: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) => Some(r),
                    _ => None,
                })
                .collect();
            let well = rectangles.iter().find(|r| r.rect == area).expect("painted meter well");
            assert_eq!(well.fill, t.meter_bg, "meter well did not follow {kind:?}");
            let light = rectangles.iter().find(|r| r.rect.height() == 4.0).expect("painted clip light");
            assert_eq!(light.fill, t.meter_clip_off, "clip light did not follow {kind:?}");
        }
    }

    #[test]
    fn taper_roundtrips_and_is_monotonic() {
        let mut last = f64::NEG_INFINITY;
        for i in 0..=100 {
            let p = i as f32 / 100.0;
            let db = pos_to_db(p);
            assert!(db >= last - 1e-9);
            last = db;
            if db > FADER_MIN_DB {
                assert!((db_to_pos(db) - p).abs() < 1e-4, "{p} → {db}");
            }
        }
        assert_eq!(db_to_pos(0.0), 0.76);
        assert_eq!(pos_to_db(1.0), 15.0);
        assert_eq!(pos_to_db(0.0), FADER_MIN_DB);
    }
}
