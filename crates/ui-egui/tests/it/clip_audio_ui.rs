//! Audio of video clips (#223): a selected video clip shows the Volume, Channel Volume and Panner
//! of the audio linked to it as well, as in Premiere, and the Volume line on audio clips in the
//! timeline can be dragged and keyframed.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls, save_shot, with_shots};
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_ui_egui::i18n;
use serde_json::json;

driver!(Driver);

/// The demo's first clip: its video on V1 and the audio linked to it on A1.
struct Pair {
    video: u64,
    audio: u64,
}

impl Driver {
    fn demo(panels: &[&str]) -> (Self, Pair) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let seq = d.exec("sequence.inspect", json!({}));
        let v = &seq["video"][0]["items"][0];
        let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
        let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
        for panel in panels {
            d.ok("ui.panel.show", json!({"panel": panel}));
        }
        d.frames(3);
        (d, pair)
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        self.element_rect(id)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn item(&self, clip: u64) -> TrackItem {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone()
    }
    /// The clip's Volume level: its value and its keyframes (media time, dB).
    fn level(&self, clip: u64) -> (f64, Vec<(i64, f64)>) {
        let it = self.item(clip);
        let p = it.effect("volume").unwrap().param("level").unwrap().clone();
        (p.value.as_f64().unwrap(), p.keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect())
    }
    fn drag(&mut self, from: (f64, f64), by: (f64, f64)) {
        self.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + by.0, "y": from.1 + by.1}, "steps": 6}));
        self.frames(3);
    }
    fn shot(&mut self, name: &str) {
        save_shot(self, 10, &format!("{name}.png"));
    }
}

fn centre(r: [f64; 4]) -> (f64, f64) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

#[test]
fn effect_controls_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let motion = d.rect("effectControls.effect.motion");
    let volume = d.rect("effectControls.effect.volume");
    assert!(volume[1] > motion[1], "Audio comes after Video: {volume:?} {motion:?}");
    // The port lays out only the rows in view (production registered every row): scroll to them.
    for fx in ["channel_volume", "panner"] {
        let id = format!("effectControls.effect.{fx}");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.rect(&id);
    }

    // the audio rows edit the audio clip
    for fx in ["motion", "opacity", "time_remap"] {
        let id = format!("effectControls.effect.{fx}.twirl");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.click(&id);
    }
    reveal_in_effect_controls(&mut d, "effectControls.volume.level.stopwatch", Driver::rect);
    d.click("effectControls.volume.level.stopwatch");
    assert!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().is_animated());
    assert!(d.item(pair.video).effect("volume").is_none());

    // only the video selected: no audio
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    assert!(d.find("effectControls.effect.volume").is_none());
    d.rect("effectControls.effect.motion");
}

/// #696: Parametric EQ on a linked A/V pair shows in Effect Controls (and Custom Setup) while the
/// video clip is selected — Effect Controls used to keep only the picture clip.
#[test]
fn effect_controls_show_audio_fx_on_a_linked_pair() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    d.exec("effects.apply", json!({"clips": [pair.video], "effect": "parametric_eq"}));
    assert_eq!(d.item(pair.audio).effects.last().map(|e| e.effect.as_str()), Some("parametric_eq"));
    // The port lays out only the rows in view (production registered every row): scroll to each.
    for fx in ["motion", "opacity", "time_remap", "volume", "channel_volume", "panner"] {
        let id = format!("effectControls.effect.{fx}");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.click(&id);
    }
    reveal_in_effect_controls(&mut d, "effectControls.effect.parametric_eq.edit", Driver::rect);
    d.rect("effectControls.effect.parametric_eq");
    d.rect("effectControls.effect.parametric_eq.edit");
}

#[test]
fn properties_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["Properties"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let scale = d.rect("properties.motion.scale.addKeyframe");
    let level = d.rect("properties.volume.level.addKeyframe");
    assert!(level[1] > scale[1]);
    d.click("properties.volume.level.addKeyframe");
    assert_eq!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().keyframes.len(), 1);

    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.audio]}));
    d.rect("properties.volume.level.addKeyframe");
    assert!(d.find("properties.motion.scale.addKeyframe").is_none());
}

/// The Properties panel gives the audio Volume number field its contextual name.
#[test]
fn properties_volume_accessible_name_uses_the_audio_context() {
    let (mut d, pair) = Driver::demo(&["Properties"]);
    d.exec("timeline.select", json!({"clips": [pair.audio]}));

    let ctx = d.harness.ctx.clone();
    // AccessKit exposes the label even on headless runners without Chinese fonts.
    ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    let previous = i18n::lang();
    d.harness.state_mut().ui.language = "zh-tw".to_owned();
    i18n::set_lang(&ctx, i18n::code_lang("zh-tw").expect("Traditional Chinese is offered"));
    d.frames(3);

    let volume = d.harness.query_by_role_and_label(Role::SpinButton, "音量").is_some();
    i18n::set_lang(&ctx, previous);
    assert!(volume, "the Volume number field has the contextual name");
}

#[test]
fn dragging_the_volume_line_changes_the_level() {
    let (mut d, pair) = Driver::demo(&[]);
    let start = d.item(pair.audio).start;
    let (before, _) = d.level(pair.audio);
    d.shot("volume-line");
    let line = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    d.drag(centre(line), (0.0, -12.0));
    let (after, keys) = d.level(pair.audio);
    assert!(after > before + 1.0, "{before} dB → {after} dB");
    assert!(keys.is_empty());
    assert_eq!(d.item(pair.audio).start, start, "the clip did not move");
    let moved = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    assert!(moved[1] < line[1] - 8.0, "the line went up with the pointer: {line:?} → {moved:?}");
    d.shot("volume-line-dragged");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).0, before, "the drag was one undo step");
}

/// `ui.timeline.hit` on an audio clip's volume line answers the clip with the `volume` kind, as a press there edits the
/// level; off the line, on the clip's body, it answers the clip with no kind.
#[test]
fn the_timeline_probe_names_the_volume_line() {
    let (mut d, pair) = Driver::demo(&[]);
    let (x, y) = centre(d.rect(&format!("timeline.clip.{}.volume", pair.audio)));
    let hit = d.ok("ui.timeline.hit", json!({"x": x, "y": y}));
    assert_eq!((hit["hit"].as_str(), hit["clip"].as_u64(), hit["kind"].as_str()), (Some("clip"), Some(pair.audio), Some("volume")), "{hit}");
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    // The edge of the clip farther from the line, a few points inside it.
    let (top, bottom) = (clip[1] + 3.0, clip[1] + clip[3] - 3.0);
    let away = if y - top > bottom - y { top } else { bottom };
    let off = d.ok("ui.timeline.hit", json!({"x": x, "y": away}));
    assert_eq!(off["hit"], "clip", "{off}");
    assert_eq!(off["clip"].as_u64(), Some(pair.audio), "the same clip: {off}");
    assert!(off["edge"].is_null() && off["kind"].is_null(), "off the line the clip's body, not an edge or the line: {off}");
}

#[test]
fn volume_keyframes_on_the_timeline() {
    let (mut d, pair) = Driver::demo(&[]);
    let id = format!("timeline.clip.{}.volume", pair.audio);
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    let (_, y) = centre(d.rect(&id));
    // the Pen tool adds keyframes on the line
    d.ok("ui.set", json!({"tool": "Pen"}));
    for f in [0.3, 0.7] {
        d.ok("ui.click", json!({"x": clip[0] + clip[2] * f, "y": y}));
        d.frames(3);
    }
    let (_, keys) = d.level(pair.audio);
    assert_eq!(keys.len(), 2, "{keys:?}");
    d.ok("ui.set", json!({"tool": "Selection"}));

    // the line between them takes both down
    d.drag((clip[0] + clip[2] * 0.5, y), (0.0, 10.0));
    let (_, low) = d.level(pair.audio);
    assert_eq!(low.iter().map(|k| k.0).collect::<Vec<_>>(), keys.iter().map(|k| k.0).collect::<Vec<_>>());
    assert!(low[0].1 < keys[0].1 - 1.0 && (low[0].1 - low[1].1).abs() < 1e-9, "{keys:?} → {low:?}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys);

    // a keyframe moves in time and level
    let k = d.rect(&format!("{id}.kf.1"));
    d.drag(centre(k), (40.0, -10.0));
    let (_, moved) = d.level(pair.audio);
    assert_eq!(moved[0], keys[0]);
    assert!(moved[1].0 > keys[1].0 && moved[1].1 > keys[1].1, "{keys:?} → {moved:?}");
    d.shot("volume-keyframes");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys, "the keyframe drag was one undo step");

    // right-click ▸ Delete
    d.ok("ui.click", json!({"id": format!("{id}.kf.0"), "button": "right"}));
    d.frames(3);
    d.click(&format!("{id}.kf.0.delete"));
    assert_eq!(d.level(pair.audio).1, keys[1..]);
}

/// Seconds as the engine's ticks.
fn ticks(seconds: f64) -> i64 {
    filmcraft_time::Tick::from_seconds_f64(seconds).0
}

impl Driver {
    /// Three audio clips of 4 s, all selected: one on A1 and one on A2 from the sequence's start, the last on A1 from
    /// 10 s on, with the playhead at 2 s. The view shows them all.
    fn three_clips() -> (Self, [u64; 3]) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let seq = d.exec("sequence.inspect", json!({}));
        let item = seq["audio"][0]["items"][0]["item"].clone();
        d.exec("edit.selectAll", json!({}));
        d.exec("edit.clear", json!({}));
        for (track, at) in [("A1", 0.0), ("A2", 0.0), ("A1", 10.0)] {
            d.exec("timeline.place", json!({"item": item, "track": track, "time": ticks(at), "sourceIn": 0, "duration": ticks(4.0), "video": false}));
        }
        let seq = d.exec("sequence.inspect", json!({}));
        let clip = |track: usize, n: usize| seq["audio"][track]["items"][n]["clip"].as_u64().unwrap();
        let clips = [clip(0, 0), clip(1, 0), clip(0, 1)];
        d.exec("timeline.select", json!({"clips": clips}));
        d.exec("playhead.set", json!({"seconds": 2.0}));
        d.ok("ui.set", json!({"tool": "Selection", "timeline": {"pps": 60.0, "scroll": 0.0}}));
        d.frames(3);
        (d, clips)
    }
    /// Gives `clip` volume keyframes at these seconds of its media, each at its level (dB).
    fn keys(&mut self, clip: u64, keys: &[(f64, f64)]) {
        let start = self.item(clip).start.0;
        for (at, level) in keys {
            self.exec("effects.addKeyframe", json!({"clip": clip, "effect": "volume", "param": "level", "time": start + ticks(*at), "value": level}));
        }
        self.frames(2);
    }
    /// Drags the volume line of `clip` `up` points with Shift held, at `share` of its width.
    fn shift_drag(&mut self, clip: u64, share: f64, up: f64) {
        let (body, line) = (self.rect(&format!("timeline.clip.{clip}")), self.rect(&format!("timeline.clip.{clip}.volume")));
        let (x, y) = (body[0] + body[2] * share, centre(line).1);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y - up}, "steps": 6, "modifiers": {"shift": true}}));
        self.frames(3);
    }
    fn selected(&self) -> Vec<u64> {
        let mut clips: Vec<u64> = self.harness.state().session.state.selection.iter().map(|c| c.0).collect();
        clips.sort_unstable();
        clips
    }
}

/// A Shift drag of one selected clip's volume line moves the volume of every selected audio clip by the same decibels,
/// as one undo step, and leaves the selection as it was. Without Shift only the dragged clip moves.
#[test]
fn a_shift_drag_moves_the_volume_of_every_selected_clip() {
    let (mut d, clips) = Driver::three_clips();
    d.exec("effects.setParam", json!({"clip": clips[1], "effect": "volume", "param": "level", "value": -9.0}));
    let levels = |d: &Driver| clips.map(|c| d.level(c).0);
    let before = levels(&d);
    d.shift_drag(clips[0], 0.75, -10.0);
    let after = levels(&d);
    let by = after[0] - before[0];
    assert!(by < -1.0, "{before:?} to {after:?}");
    for (a, b) in after.iter().zip(before) {
        assert!((a - b - by).abs() < 1e-6, "all by the same: {before:?} to {after:?}");
    }
    let mut all = clips.to_vec();
    all.sort_unstable();
    assert_eq!(d.selected(), all);
    d.exec("edit.undo", json!({}));
    assert_eq!(levels(&d), before, "one undo step");

    let line = d.rect(&format!("timeline.clip.{}.volume", clips[0]));
    d.drag((line[0] + line[2] * 0.75, centre(line).1), (0.0, 10.0));
    let alone = levels(&d);
    assert!(alone[0] < before[0] - 1.0 && alone[1..] == before[1..], "{before:?} to {alone:?}");
}

/// A selected clip on a locked track keeps its level: the Shift drag moves the other selected clips without it.
#[test]
fn a_shift_drag_leaves_a_selected_clip_on_a_locked_track_alone() {
    let (mut d, clips) = Driver::three_clips();
    d.exec("effects.setParam", json!({"clip": clips[1], "effect": "volume", "param": "level", "value": -9.0}));
    d.exec("timeline.setTrack", json!({"track": "A2", "locked": true}));
    d.frames(2);
    assert!(d.selected().contains(&clips[1]), "premise: the clip on the locked track is still selected");
    let levels = |d: &Driver| clips.map(|c| d.level(c).0);
    let before = levels(&d);
    d.shift_drag(clips[0], 0.75, -10.0);
    let after = levels(&d);
    let by = after[0] - before[0];
    assert!(by < -1.0 && (after[2] - before[2] - by).abs() < 1e-6, "the unlocked clips move together: {before:?} to {after:?}");
    assert_eq!(after[1], before[1], "the locked track's clip stays");
}

/// Clips with volume keyframes move at the playhead, wherever the line was grabbed: the keyframe on the playhead, or
/// the two around it. A clip the playhead is not on moves as a whole.
#[test]
fn a_shift_drag_moves_the_keyframes_at_the_playhead() {
    let (mut d, clips) = Driver::three_clips();
    d.keys(clips[0], &[(0.5, 0.0), (1.0, -3.0), (3.0, -6.0), (3.5, 0.0)]);
    let playhead = d.harness.state().session.playhead().seconds();
    d.keys(clips[1], &[(1.0, 0.0), (playhead, -4.0), (3.0, 0.0)]);
    d.keys(clips[2], &[(1.0, -2.0), (3.0, -8.0)]);
    d.frames(2);
    let keys = |d: &Driver| clips.map(|c| d.level(c).1);
    let before = keys(&d);
    // the stretch before the first keyframe, away from the playhead
    d.shift_drag(clips[0], 0.05, -10.0);
    let after = keys(&d);
    let moved: Vec<Vec<f64>> = after.iter().zip(&before).map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.1 - b.1).collect()).collect();
    let by = moved[0][1];
    assert!(by < -1.0, "{moved:?}");
    let want = [vec![0.0, by, by, 0.0], vec![0.0, by, 0.0], vec![by, by]];
    for (got, want) in moved.iter().zip(&want) {
        assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-6), "{moved:?} for {want:?}");
    }
    let times = |keys: &[Vec<(i64, f64)>; 3]| keys.clone().map(|k| k.iter().map(|k| k.0).collect::<Vec<_>>());
    assert_eq!(times(&after), times(&before), "no keyframe moves in time");

    d.exec("edit.undo", json!({}));
    assert_eq!(keys(&d), before, "one undo step");

    // a keyframe grabbed with Shift moves the others too, and only up and down
    let key = centre(d.rect(&format!("timeline.clip.{}.volume.kf.1", clips[1])));
    d.ok("ui.drag", json!({"from": {"x": key.0, "y": key.1}, "to": {"x": key.0 + 40.0, "y": key.1 + 10.0}, "steps": 6, "modifiers": {"shift": true}}));
    d.frames(3);
    let after = keys(&d);
    assert!(after[1][1].1 < before[1][1].1 - 1.0 && after[0][1].1 < before[0][1].1 - 1.0, "{before:?} to {after:?}");
    assert_eq!(times(&after), times(&before));
}

/// The clips keep their distance in decibels: they all stop where the loudest reaches the top of the range, and one
/// that is already at the bottom does not hold the others up there.
#[test]
fn a_shift_drag_stops_all_clips_where_one_reaches_the_end_of_the_range() {
    let (mut d, clips) = Driver::three_clips();
    let set = |d: &mut Driver, clip: u64, db: f64| {
        d.exec("effects.setParam", json!({"clip": clip, "effect": "volume", "param": "level", "value": db}));
    };
    set(&mut d, clips[1], 14.0);
    d.shift_drag(clips[0], 0.75, 14.0);
    assert_eq!(clips.map(|c| d.level(c).0), [1.0, 15.0, 1.0]);
    d.exec("edit.undo", json!({}));

    set(&mut d, clips[1], -96.0);
    d.shift_drag(clips[0], 0.75, -10.0);
    let [dragged, silent, other] = clips.map(|c| d.level(c).0);
    assert!(dragged < -1.0 && dragged == other && silent == -96.0, "{dragged} {silent} {other}");
}

/// A keyframe trimmed off the clip still shapes its line, so beside the playhead it moves too: the level there changes
/// by as much as the other clips'.
#[test]
fn a_shift_drag_moves_a_trimmed_off_keyframe_beside_the_playhead() {
    let (mut d, clips) = Driver::three_clips();
    d.keys(clips[0], &[(0.5, 0.0), (1.0, 0.0), (3.0, -6.0)]);
    d.exec("timeline.trim", json!({"clip": clips[0], "edge": "out", "delta": -ticks(1.5)}));
    d.frames(2);
    let keys = |d: &Driver| d.level(clips[0]).1.iter().map(|k| k.1).collect::<Vec<_>>();
    let (before, still) = (keys(&d), d.level(clips[1]).0);
    assert_eq!(before.len(), 3, "premise: the keyframe is kept");
    d.shift_drag(clips[1], 0.75, -10.0);
    let by = d.level(clips[1]).0 - still;
    let moved: Vec<f64> = keys(&d).iter().zip(&before).map(|(a, b)| a - b).collect();
    assert!(by < -1.0 && moved.iter().zip([0.0, by, by]).all(|(a, b)| (a - b).abs() < 1e-6), "{moved:?}, the other clip by {by}");
}

/// Switching an audio clip to Panner exposes its Balance line, reports `kind: "panner"` (not
/// `"volume"`) from `ui.timeline.hit`, supports Pen-tool keyframing and dragging, and resets on
/// project change so clip IDs from one project never leak into the next.
#[test]
fn panner_and_opacity_clip_keyframes_and_project_reset() {
    let (mut d, pair) = Driver::demo(&[]);

    // 1. Switch audio clip to Panner via `timeline.clipLane`.
    d.ok("ui.menu.invoke", json!({"command": "timeline.clipLane", "params": {"clips": [pair.audio], "lane": "panner"}}));
    d.frames(3);
    let pan_id = format!("timeline.clip.{}.panner", pair.audio);
    let pan_line = d.rect(&pan_id);
    let (px, py) = centre(pan_line);
    let hit = d.ok("ui.timeline.hit", json!({"x": px, "y": py}));
    assert_eq!((hit["hit"].as_str(), hit["clip"].as_u64(), hit["kind"].as_str()), (Some("clip"), Some(pair.audio), Some("panner")), "{hit}");

    // Dragging the Panner line up pans right (> 0), and undoing restores 0.
    d.drag((px, py), (0.0, -10.0));
    let bal = d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().value.as_f64().unwrap();
    assert!(bal > 5.0, "dragging panner line up moved balance right: {bal}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().value.as_f64().unwrap(), 0.0);

    // Pen tool adds a Panner keyframe, right-click Delete removes it.
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    let (_, py2) = centre(d.rect(&pan_id));
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.ok("ui.click", json!({"x": clip[0] + clip[2] * 0.5, "y": py2}));
    d.frames(3);
    assert_eq!(d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().keyframes.len(), 1);
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.ok("ui.click", json!({"id": format!("{pan_id}.kf.0"), "button": "right"}));
    d.frames(3);
    d.click(&format!("{pan_id}.kf.0.delete"));
    assert!(d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().keyframes.is_empty());

    // 2. Video clips default to no line; switching to Opacity shows `timeline.clip.<id>.opacity`
    // and reports `kind: "opacity"` from `ui.timeline.hit`.
    assert!(d.find(&format!("timeline.clip.{}.opacity", pair.video)).is_none(), "video clips default to None");
    d.ok("ui.menu.invoke", json!({"command": "timeline.clipLane", "params": {"clips": [pair.video], "lane": "opacity"}}));
    d.frames(3);
    let op_id = format!("timeline.clip.{}.opacity", pair.video);
    let op_line = d.rect(&op_id);
    let (ox, oy) = centre(op_line);
    let op_hit = d.ok("ui.timeline.hit", json!({"x": ox, "y": oy}));
    assert_eq!((op_hit["hit"].as_str(), op_hit["clip"].as_u64(), op_hit["kind"].as_str()), (Some("clip"), Some(pair.video), Some("opacity")), "{op_hit}");
    d.drag((ox, oy), (0.0, 12.0));
    let op_val = d.item(pair.video).effect("opacity").unwrap().param("opacity").unwrap().value.as_f64().unwrap();
    assert!(op_val < 95.0, "dragging opacity line down lowered opacity: {op_val}");

    // 3. Replacing the project resets per-clip lane overrides (no ID leakage across projects).
    d.exec("file.openDemoProject", json!({"force": true}));
    d.frames(3);
    assert!(d.harness.state().ui.timeline.audio_clip_lanes.is_empty());
    assert!(d.harness.state().ui.timeline.video_clip_lanes.is_empty());
}

/// Header keyframes menu guards: rejects toggling keyframes on locked tracks or when the playhead
/// is outside the clip's playable range, and skips trimmed-off keyframes during Next Keyframe.
#[test]
fn header_keyframes_menu_guards_and_visible_navigation() {
    let (mut d, pair) = Driver::demo(&[]);
    let audio = d.item(pair.audio);
    d.exec("timeline.select", json!({"clips": [pair.audio], "linked": false}));
    // Add two keyframes: one on a real frame inside the clip and one that will be trimmed past the out point.
    d.exec("playhead.set", json!({"time": audio.start.0 + audio.duration.0 / 3}));
    let inside = d.harness.state().session.playhead().0;
    let trimmed = audio.start.0 + audio.duration.0 * 3 / 4;
    d.exec("effects.addKeyframe", json!({"clip": pair.audio, "effect": "volume", "param": "level", "time": inside, "value": -6.0}));
    d.exec("effects.addKeyframe", json!({"clip": pair.audio, "effect": "volume", "param": "level", "time": trimmed, "value": -12.0}));
    // Trim the out point earlier than `trimmed`.
    let trim_delta = -(audio.duration.0 / 2);
    d.exec("timeline.trim", json!({"clip": pair.audio, "edge": "out", "mode": "regular", "delta": trim_delta, "linked": false}));
    let trimmed_item = d.item(pair.audio);
    assert!(trimmed_item.end().0 < trimmed, "premise: second keyframe is past the new out point");

    // Place playhead at the visible inside keyframe: Next Keyframe must NOT jump to the trimmed-off key.
    d.exec("playhead.set", json!({"time": inside}));
    let at_inside = d.harness.state().session.playhead().0;
    d.frames(2);
    d.click("timeline.track.A1.keyframes");
    assert!(d.find("timeline.track.A1.keyframes.next").is_some());
    d.click("timeline.track.A1.keyframes.next");
    assert_eq!(d.harness.state().session.playhead().0, at_inside, "Next Keyframe did not jump past the clip's out point");

    // Place playhead strictly past the clip end: Add/Remove Keyframe must NOT add or delete a key.
    let count_before = d.level(pair.audio).1.len();
    d.exec("playhead.set", json!({"time": trimmed_item.end().0 + ticks(0.5)}));
    assert!(d.harness.state().session.playhead() >= trimmed_item.end(), "premise: playhead is past clip end");
    d.frames(2);
    d.click("timeline.track.A1.keyframes");
    d.click("timeline.track.A1.keyframes.toggle");
    assert_eq!(d.level(pair.audio).1.len(), count_before, "playhead past clip end must not toggle keyframes");

    // Place playhead inside clip on a locked track: Add/Remove Keyframe must NOT edit locked track.
    d.exec("playhead.set", json!({"time": at_inside}));
    d.exec("timeline.setTrack", json!({"track": "A1", "locked": true}));
    d.frames(2);
    d.click("timeline.track.A1.keyframes");
    d.click("timeline.track.A1.keyframes.toggle");
    assert_eq!(d.level(pair.audio).1.len(), count_before, "locked track must not toggle keyframes");

    // Unlock track: Add/Remove Keyframe removes the keyframe at the playhead.
    d.exec("timeline.setTrack", json!({"track": "A1", "locked": false}));
    d.frames(2);
    d.click("timeline.track.A1.keyframes");
    d.click("timeline.track.A1.keyframes.toggle");
    assert_eq!(d.level(pair.audio).1.len(), count_before - 1, "unlocked track toggled keyframe at playhead");
}

/// Timeline Display Settings All-Tracks height controls resize both video and audio tracks
/// smoothly across the full supported height range.
#[test]
fn settings_all_tracks_height_controls_resize_both_halves() {
    let (mut d, _) = Driver::demo(&[]);
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 80.0, "audioTrackHeight": 40.0}}));
    d.frames(2);

    // Open Timeline Display Settings popover.
    d.click("timeline.toggle.settings");
    d.click("timeline.trackHeight.equalize");
    let (ve, ae) = (d.harness.state().ui.timeline.video_track_h, d.harness.state().ui.timeline.audio_track_h);
    assert!((ve - ae).abs() < 0.5, "Equalize matched video ({ve}) and audio ({ae}) track heights");

    d.click("timeline.trackHeight.plus");
    let (vp, ap) = (d.harness.state().ui.timeline.video_track_h, d.harness.state().ui.timeline.audio_track_h);
    assert!(vp > ve && ap > ae, "+ grew both track halves: ({ve},{ae}) -> ({vp},{ap})");

    d.click("timeline.trackHeight.minus");
    let (vm, am) = (d.harness.state().ui.timeline.video_track_h, d.harness.state().ui.timeline.audio_track_h);
    assert!((vm - ve).abs() < 0.5 && (am - ae).abs() < 0.5, "− reversed +: ({vm},{am}) vs ({ve},{ae})");

    // Clicking the right end of the slider reaches the full maximum (> 200 px, not capped at 160).
    let slider = d.rect("timeline.trackHeight.slider");
    d.ok("ui.click", json!({"x": slider[0] + slider[2] - 2.0, "y": slider[1] + slider[3] * 0.5}));
    d.frames(3);
    let (vs, as_) = (d.harness.state().ui.timeline.video_track_h, d.harness.state().ui.timeline.audio_track_h);
    assert!(vs > 200.0 && (vs - as_).abs() < 0.5, "slider covers full height range up to MAX_TRACK_H: {vs}/{as_}");
}
