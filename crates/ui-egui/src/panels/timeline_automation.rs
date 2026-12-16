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
use craft::ui::display::Divider;
use craft::ui::menu::MenuItem;
use egui::{Rect, Ui};
use filmcraft_project::mixer::{FADER_MIN_DB, LANE_MUTE, LANE_PAN, LANE_VOLUME, lane_info, parse_fx_lane, send_lane};
use filmcraft_project::{ClipId, ParamKind, Track, TrackId};
use filmcraft_time::Tick;

use super::mixer::{FADER_RANGE, FADER_SCALE};
use super::timeline::lines::{LineData, sampled};
use super::timeline_volume::{
    self, ClipLaneSpec, playhead_inside_clip, prune_hidden_keyframe_selection, step_clip_keyframe, toggle_clip_keyframe_at_playhead, visible_keyframe_times,
};
use crate::FilmcraftApp;
use crate::i18n::{I18N, lang};
use crate::state::{AudioClipLane, VideoClipLane};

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
/// Whether `lane` is a currently available automation lane on `tr` (e.g. rejects removed sends).
pub(super) fn has_lane(tr: &Track, lane: &str) -> bool {
    lane_options(tr).iter().any(|(k, _)| k == lane)
}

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

/// The rows of the `keyframes` track action's menu of `track`: clip keyframe lanes (None/Opacity
/// for video tracks; Volume/Panner + track automation lanes for audio tracks), plus playhead
/// Add/Remove Keyframe and Previous/Next Keyframe navigation for a selected clip on the track.
pub(crate) fn header_menu(app: &mut FilmcraftApp, ui: &mut Ui, track: TrackId, _anchor: Rect) {
    app.ui.timeline.sync_clip_lanes_epoch(app.session.document_epoch);
    let Some((label, is_video, locked, track_clips, selected_clip, lanes)) = app.session.active_sequence().and_then(|seq| {
        let label = super::timeline::model::track_label(seq, track)?;
        let (tr, is_video) = if let Some(tr) = seq.video_tracks.iter().find(|t| t.id == track) {
            (tr, true)
        } else {
            let tr = seq.audio_tracks.iter().find(|t| t.id == track)?;
            (tr, false)
        };
        let track_clips: Vec<ClipId> = tr.items.iter().map(|it| it.id).collect();
        let sel_on_track: Vec<ClipId> = app.session.state.selection.iter().copied().filter(|id| tr.item(*id).is_some()).collect();
        let selected_clip = sel_on_track.first().copied();
        let lanes = if is_video { Vec::new() } else { lane_options(tr) };
        Some((label, is_video, tr.locked, track_clips, (selected_clip, sel_on_track), lanes))
    }) else {
        return;
    };
    let (selected_clip, sel_on_track) = selected_clip;
    let target_clips: &[ClipId] = if sel_on_track.is_empty() { &track_clips } else { &sel_on_track };
    let showing = app.ui.timeline.track_lanes.get(&track.0).cloned();

    if is_video {
        MenuItem::heading(I18N.t(lang(), "Clip Keyframes").to_owned()).show(ui);
        let mut chosen_video: Option<VideoClipLane> = None;
        for (key, text, lane) in [("none", "None", VideoClipLane::None), ("opacity", "Opacity", VideoClipLane::Opacity)] {
            let active = !target_clips.is_empty() && target_clips.iter().all(|c| app.ui.timeline.video_clip_lane(*c) == lane);
            let row =
                MenuItem::new(I18N.t(lang(), text).to_owned()).radio_mark(active).automation_key(format!("timeline.track.{label}.keyframes.{key}")).show(ui);
            if row.ran {
                chosen_video = Some(lane);
            }
        }
        if let Some(lane) = chosen_video {
            let spec = (lane == VideoClipLane::Opacity).then_some(ClipLaneSpec::VideoOpacity);
            let seq = app.session.active_sequence();
            for &clip in target_clips {
                app.ui.timeline.video_clip_lanes.insert(clip.0, lane);
                if let Some((_, it)) = seq.and_then(|s| s.find_item(clip)) {
                    prune_hidden_keyframe_selection(&mut app.ui.keyframe_selection, it, spec);
                }
            }
        }
    } else {
        let mut chosen_track: Option<Option<String>> = None;
        let mut chosen_audio: Option<AudioClipLane> = None;
        let clip_mode = showing.is_none();
        let clip_row = MenuItem::new(I18N.t(lang(), "Clip Keyframes").to_owned())
            .radio_mark(clip_mode)
            .automation_key(format!("timeline.track.{label}.keyframes.clip"))
            .show(ui);
        if clip_row.ran {
            chosen_track = Some(None);
        }
        for (key, text, lane) in [("clip.volume", "Volume", AudioClipLane::Volume), ("clip.panner", "Panner", AudioClipLane::Panner)] {
            let active = clip_mode && !target_clips.is_empty() && target_clips.iter().all(|c| app.ui.timeline.audio_clip_lane(*c) == lane);
            let row =
                MenuItem::new(I18N.t(lang(), text).to_owned()).radio_mark(active).automation_key(format!("timeline.track.{label}.keyframes.{key}")).show(ui);
            if row.ran {
                chosen_audio = Some(lane);
            }
        }
        MenuItem::heading(I18N.t(lang(), "Track Keyframes").to_owned()).show(ui);
        for (key, name) in &lanes {
            let row = MenuItem::new(craft::keymap::mnemonic::literal(name))
                .radio_mark(showing.as_deref() == Some(key.as_str()))
                .automation_key(format!("timeline.track.{label}.keyframes.{key}"))
                .show(ui);
            if row.ran {
                chosen_track = Some(Some(key.clone()));
            }
        }
        if let Some(lane) = chosen_audio {
            app.ui.timeline.track_lanes.remove(&track.0);
            let spec = match lane {
                AudioClipLane::Volume => ClipLaneSpec::AudioVolume,
                AudioClipLane::Panner => ClipLaneSpec::AudioPanner,
            };
            let seq = app.session.active_sequence();
            for &clip in target_clips {
                app.ui.timeline.audio_clip_lanes.insert(clip.0, lane);
                if let Some((_, it)) = seq.and_then(|s| s.find_item(clip)) {
                    prune_hidden_keyframe_selection(&mut app.ui.keyframe_selection, it, Some(spec));
                }
            }
        } else if let Some(track_choice) = chosen_track {
            match track_choice {
                Some(lane) => {
                    app.ui.timeline.track_lanes.insert(track.0, lane);
                    let seq = app.session.active_sequence();
                    for &clip in &track_clips {
                        if let Some((_, it)) = seq.and_then(|s| s.find_item(clip)) {
                            prune_hidden_keyframe_selection(&mut app.ui.keyframe_selection, it, None);
                        }
                    }
                }
                None => {
                    app.ui.timeline.track_lanes.remove(&track.0);
                }
            }
        }
    }

    // Selected-clip playhead keyframe toggle & visible-range navigation.
    if let Some(clip) = selected_clip
        && let Some((spec, can_toggle, has_prev, has_next)) = app.session.active_sequence().and_then(|seq| {
            let spec = timeline_volume::active_lane(&app.ui.timeline, seq, clip)?;
            let (_, it) = seq.find_item(clip)?;
            let playhead = app.session.playhead();
            let times = visible_keyframe_times(it, spec);
            let can_toggle = !locked && playhead_inside_clip(it, playhead);
            let has_prev = times.iter().any(|&t| t < playhead);
            let has_next = times.iter().any(|&t| t > playhead);
            Some((spec, can_toggle, has_prev, has_next))
        })
    {
        Divider::horizontal().show(ui);
        let toggle = MenuItem::new(I18N.t(lang(), "Add/Remove Keyframe").to_owned())
            .enabled(can_toggle)
            .automation_key(format!("timeline.track.{label}.keyframes.toggle"))
            .show(ui);
        if toggle.ran
            && let Err(e) = toggle_clip_keyframe_at_playhead(&mut app.session, track, clip, spec)
        {
            app.ui.status = e;
        }
        let prev = MenuItem::new(I18N.t(lang(), "Previous Keyframe").to_owned())
            .enabled(has_prev)
            .automation_key(format!("timeline.track.{label}.keyframes.prev"))
            .show(ui);
        if prev.ran {
            app.stop_for_scrub();
            step_clip_keyframe(&mut app.session, clip, spec, false);
        }
        let next = MenuItem::new(I18N.t(lang(), "Next Keyframe").to_owned())
            .enabled(has_next)
            .automation_key(format!("timeline.track.{label}.keyframes.next"))
            .show(ui);
        if next.ran {
            app.stop_for_scrub();
            step_clip_keyframe(&mut app.session, clip, spec, true);
        }
    }
}
