//! Track keyframes in the timeline.
//!
//! An audio track can show one of its automation lanes (Volume, Panner, Mute, send levels, insert
//! parameters) instead of clip keyframes: the header's keyframe button picks it (Premiere's
//! "Show Keyframes ▸ Track Keyframes"). The lane is drawn across the whole track as a value line with
//! keyframes; its edits go through `mixer.setKeyframe` / `mixer.moveKeyframe` / `mixer.deleteKeyframe`.
//!
//! Automation ids: `timeline.track.A1.keyframes` (the header button) with its menu entries
//! (`timeline.track.A1.keyframes.<lane>`, `….clip`), `timeline.track.A1.lane` (the line) and
//! `timeline.track.A1.lane.kf.<n>` (the keys).

use craft::timeline::ValueKey;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::menu::MenuItem;
use egui::{Rect, Ui};
use filmcraft_project::mixer::{FADER_MIN_DB, LANE_MUTE, LANE_PAN, LANE_VOLUME, lane_info, parse_fx_lane, send_lane};
use filmcraft_project::{ParamKind, Track, TrackId};
use filmcraft_time::Tick;

use super::mixer::{FADER_RANGE, FADER_SCALE};
use super::timeline::lines::{LineData, sampled};
use crate::FilmcraftApp;
use crate::i18n::{I18N, lang};

/// The lanes an audio track can show: (key, label).
pub fn lane_options(tr: &Track) -> Vec<(String, String)> {
    let mut v = vec![
        (LANE_VOLUME.to_string(), tl!("Volume").to_string()),
        (LANE_PAN.to_string(), tl!("Panner").to_string()),
        (LANE_MUTE.to_string(), tl!("Mute").to_string()),
    ];
    for (i, s) in tr.mixer.sends.iter().enumerate() {
        let _ = s;
        v.push((send_lane(i), tlf!("Send {n} Level", n = i + 1)));
    }
    for (slot, e) in tr.effects.iter().enumerate() {
        let Some(def) = e.def() else { continue };
        for p in def.params.iter().filter(|p| matches!(p.kind, ParamKind::Float { .. }) && p.animatable) {
            v.push((filmcraft_project::mixer::fx_lane(slot, p.id), format!("{}: {}", I18N.t(lang(), def.name), I18N.t(lang(), p.label))));
        }
    }
    v
}

/// Value range of a lane: (min, max, hold).
fn range(tr: &Track, key: &str) -> (f64, f64, bool) {
    if let Some(i) = lane_info(key) {
        return (i.min, i.max, i.hold);
    }
    if let Some((slot, pid)) = parse_fx_lane(key)
        && let Some(ParamKind::Float { soft_min, soft_max, .. }) = tr.effects.get(slot).and_then(|e| e.def()).and_then(|d| d.param(pid)).map(|p| p.kind.clone())
    {
        return (soft_min, soft_max, false);
    }
    (0.0, 1.0, false)
}

/// Whether lane `key` is a level on the fader's scale.
pub(crate) fn on_fader(key: &str) -> bool {
    key == LANE_VOLUME || key.starts_with("send.")
}

/// 0 (bottom) … 1 (top) for a value.
fn norm(tr: &Track, key: &str, v: f64) -> f32 {
    if on_fader(key) {
        return FADER_SCALE.position(&FADER_RANGE, v) as f32;
    }
    let (lo, hi, _) = range(tr, key);
    (((v - lo) / (hi - lo).max(1e-9)) as f32).clamp(0.0, 1.0)
}

/// The value of lane `key` at position `n` (0 bottom … 1 top): the inverse of [`norm`]. The bottom of the fader's scale
/// is silence.
pub(crate) fn denorm(tr: &Track, key: &str, n: f32) -> f64 {
    if on_fader(key) {
        let db = FADER_SCALE.value_at(&FADER_RANGE, f64::from(n.clamp(0.0, 1.0)));
        return if db <= FADER_MIN_DB + 0.5 { FADER_MIN_DB } else { db };
    }
    let (lo, hi, hold) = range(tr, key);
    let v = lo + (hi - lo) * n.clamp(0.0, 1.0) as f64;
    if hold { v.round() } else { v }
}

/// The stored automation (shown even when the strip's mode is Off).
fn lane_at(tr: &Track, key: &str, t: Tick) -> f64 {
    match tr.lane(key).filter(|p| p.is_animated()) {
        Some(p) if range(tr, key).2 => {
            let i = p.keyframes.partition_point(|k| k.time <= t);
            p.keyframes[i.saturating_sub(1)].value.as_f64().unwrap_or(0.0)
        }
        Some(p) => p.scalar_at(t),
        None => tr.lane_static(key).unwrap_or(0.0),
    }
}

/// The line of lane `lane` of `tr`, named `label` (`A1`), from the start to `end` or the last key. A lane that holds
/// its value (Mute) steps at its keys. `None` when the track has no such lane.
pub(super) fn track_line(tr: &Track, lane: &str, label: &str, end: Tick) -> Option<LineData> {
    let name = lane_options(tr).into_iter().find(|(k, _)| k == lane).map(|(_, l)| l)?;
    let hold = range(tr, lane).2;
    let position = |v: f64| {
        let n = norm(tr, lane, v);
        if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 }
    };
    let keys: Vec<ValueKey> =
        tr.lane_keyframes(lane).iter().map(|k| ValueKey::new(k.time.max(Tick::ZERO), position(k.value.as_f64().unwrap_or(0.0)))).collect();
    let last = keys.iter().map(|k| k.at).max().unwrap_or(Tick::ZERO);
    let mut anchors = vec![Tick::ZERO, end.max(last)];
    anchors.extend(keys.iter().map(|k| k.at));
    if hold {
        // a tick before each key still shows the value being left, so the line steps there
        anchors.extend(keys.iter().map(|k| Tick(k.at.0.saturating_sub(1)).max(Tick::ZERO)));
    }
    let points = sampled(anchors, |t| position(lane_at(tr, lane, t)));
    Some(LineData { points, keys, name: Some(name), key: format!("timeline.track.{label}.lane") })
}

/// The rows of the `keyframes` track action's menu of `track`: Clip Keyframes, then one row per lane of the track.
/// `menus::show` calls it inside the menu it opens for a `MenuTarget::Keyframes` request, which `anchor` (the header
/// button's rect) hangs from; a pick closes that menu.
pub(crate) fn header_menu(app: &mut FilmcraftApp, ui: &mut Ui, pane: crate::dock::PanelKind, track: TrackId, _anchor: Rect) {
    let secondary = pane == crate::dock::PanelKind::Timeline2;
    let prefix = if secondary { "timeline2" } else { "timeline" };
    let Some((label, lanes)) = app.timeline_pane_sequence(pane).and_then(|id| app.session.project.sequence(id)).and_then(|seq| {
        let tr = seq.audio_tracks.iter().find(|t| t.id == track)?;
        Some((super::timeline::model::track_label(seq, track)?, lane_options(tr)))
    }) else {
        return;
    };
    let showing = (if secondary { &app.ui.timeline2 } else { &app.ui.timeline }).track_lanes.get(&track.0).cloned();
    let mut chosen: Option<Option<String>> = None;
    let clip = MenuItem::new(I18N.t(lang(), "Clip Keyframes").to_owned())
        .radio_mark(showing.is_none())
        .automation_key(format!("{prefix}.track.{label}.keyframes.clip"))
        .show(ui);
    if clip.ran {
        chosen = Some(None);
    }
    MenuItem::heading(I18N.t(lang(), "Track Keyframes").to_owned()).show(ui);
    for (key, name) in &lanes {
        let row = MenuItem::new(craft::keymap::mnemonic::literal(name))
            .radio_mark(showing.as_deref() == Some(key.as_str()))
            .automation_key(format!("{prefix}.track.{label}.keyframes.{key}"))
            .show(ui);
        if row.ran {
            chosen = Some(Some(key.clone()));
        }
    }
    let track_lanes = if secondary { &mut app.ui.timeline2.track_lanes } else { &mut app.ui.timeline.track_lanes };
    match chosen {
        Some(Some(lane)) => {
            track_lanes.insert(track.0, lane);
        }
        Some(None) => {
            track_lanes.remove(&track.0);
        }
        None => {}
    }
}
