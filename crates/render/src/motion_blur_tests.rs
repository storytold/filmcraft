//! Motion blur of keyframed moves: the shutter of the Transform effect.

use super::*;
use filmcraft_geom::Vec2;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaSource};
use filmcraft_project::{ClipId, EffectInstance, Keyframe, Label, MediaClip, MediaRef, Param, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const R: FrameRate = FrameRate::FPS_24;

struct Scene {
    p: Project,
    seq: ItemId,
    map: SourceMap,
}

fn scene(tracks: usize) -> Scene {
    let mut p = Project::new("blur");
    let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: R, ..Default::default() }, tracks, 0, None);
    Scene { p, seq, map: SourceMap::default() }
}

impl Scene {
    /// A red matte of the sequence's size.
    fn matte(&mut self) -> ItemId {
        let g = GeneratorSource::new(Generator::ColorMatte { color: [1.0, 0.0, 0.0, 1.0] }, 320, 180, R, Tick(100 * TICKS_PER_SECOND));
        let clip = MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info: g.info().clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        };
        let id = self.p.add_item("matte", Label::Iris, ItemKind::Media(Box::new(clip)), None);
        self.map.0.insert(id, Arc::new(g) as SharedSource);
        id
    }

    /// `item` on `track` for 48 frames from the start of the sequence.
    fn place(&mut self, track: usize, item: ItemId) -> ClipId {
        let ti = self.p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, R.tick_of(48)), R).unwrap();
        let id = ti.id;
        let s = self.p.sequence_mut(self.seq).unwrap();
        s.video_tracks[track].items.push(ti);
        s.video_tracks[track].sort();
        id
    }

    fn clip(&mut self, c: ClipId) -> &mut TrackItem {
        self.p.sequence_mut(self.seq).unwrap().find_item_mut(c).unwrap().1
    }

    fn at(&self, frame: i64) -> Image {
        render_sequence(&self.p, self.seq, R.tick_of(frame), RenderOptions::default(), &self.map)
    }
}

/// Keyframes of a point that goes evenly through `(frame of the media, x)`.
fn slide(keys: &[(i64, f64)]) -> Param {
    let mut p = Param::new(ParamValue::Vec2(Vec2::new(160.0, 90.0)));
    p.keyframes = keys.iter().map(|&(f, x)| Keyframe::new(R.tick_of(f), ParamValue::Vec2(Vec2::new(x, 90.0)))).collect();
    p
}

/// Transform that narrows the picture to a column and slides it, its own shutter open for 180°.
fn sliding_transform(keys: &[(i64, f64)]) -> EffectInstance {
    let mut e = find_effect("transform").unwrap().instance();
    e.params.insert("uniform_scale".into(), Param::new(ParamValue::Bool(false)));
    e.params.insert("scale_width".into(), Param::new(ParamValue::Float(5.0)));
    e.params.insert("shutter_override".into(), Param::new(ParamValue::Bool(true)));
    e.params.insert("anchor".into(), Param::new(ParamValue::Vec2(Vec2::new(160.0, 90.0))));
    e.params.insert("position".into(), slide(keys));
    e
}

fn largest_difference(a: &Image, b: &Image) -> f32 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// The clip of a scene with one sliding Transform on a matte.
fn transform_scene(keys: &[(i64, f64)]) -> (Scene, ClipId) {
    let mut s = scene(1);
    let red = s.matte();
    let c = s.place(0, red);
    s.clip(c).effects.insert(0, sliding_transform(keys));
    (s, c)
}

/// The sliding Transform on an adjustment layer over a matte.
fn adjustment_scene(keys: &[(i64, f64)]) -> (Scene, ClipId) {
    let mut s = scene(2);
    let red = s.matte();
    s.place(0, red);
    let adj = s.p.add_item("adj", Label::Iris, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: R, duration: R.tick_of(48) }, None);
    let c = s.place(1, adj);
    s.clip(c).effects.insert(0, sliding_transform(keys));
    (s, c)
}

#[test]
fn a_transform_on_a_clip_at_another_speed_blurs_as_far_as_the_picture_moves() {
    for build in [transform_scene, adjustment_scene] {
        // the same move over the sequence's 24 frames, on clips whose media passes at another rate
        let (normal, _) = build(&[(0, 40.0), (24, 280.0)]);
        for (speed, media_frames) in [(2.0, 48), (0.5, 12)] {
            let (mut other, c) = build(&[(0, 40.0), (media_frames, 280.0)]);
            other.clip(c).speed = speed;
            let d = largest_difference(&normal.at(12), &other.at(12));
            assert!(d < 0.01, "speed {speed}: {d}");
        }
    }
}

#[test]
fn a_transform_held_still_by_a_frame_hold_is_sharp() {
    // Hold Filters stops the effects with the picture: nothing moves, so nothing blurs
    let (mut s, c) = transform_scene(&[(0, 40.0), (48, 280.0)]);
    let moving = s.at(24);
    let it = s.clip(c);
    (it.frame_hold, it.hold_filters) = (Some(R.tick_of(24)), true);
    let held = s.at(24);
    s.clip(c).effects[0].params.insert("shutter_override".into(), Param::new(ParamValue::Bool(false)));
    assert!(largest_difference(&held, &s.at(24)) < 0.01, "the held picture is blurred");
    assert!(largest_difference(&held, &moving) > 0.1, "the moving picture is not blurred");
    // without Hold Filters the effects go on over the held picture, and so does the blur
    s.clip(c).effects[0].params.insert("shutter_override".into(), Param::new(ParamValue::Bool(true)));
    s.clip(c).hold_filters = false;
    assert!(largest_difference(&s.at(24), &moving) < 0.01);
}

#[test]
fn a_transform_on_a_reversed_clip_blurs_like_the_same_move_the_other_way() {
    let (there, _) = transform_scene(&[(0, 280.0), (48, 40.0)]);
    // 48 frames at 200 %, backwards through 96 frames of media
    let (mut back, c) = transform_scene(&[(0, 40.0), (96, 280.0)]);
    let it = back.clip(c);
    (it.reverse, it.speed) = (true, 2.0);
    let d = largest_difference(&there.at(20), &back.at(20));
    assert!(d < 0.01, "{d}");
}

#[test]
fn the_effect_speed_is_how_fast_the_time_of_the_effects_passes() {
    let (mut s, c) = transform_scene(&[(0, 40.0), (48, 280.0)]);
    for (speed, reverse, hold, hold_filters) in [(2.0, false, false, false), (0.5, true, false, false), (2.0, true, true, true), (2.0, false, true, false)] {
        let it = s.clip(c);
        (it.speed, it.reverse, it.frame_hold, it.hold_filters) = (speed, reverse, hold.then_some(R.tick_of(6)), hold_filters);
        let passed = (it.effect_time_at(R.tick_of(24)) - it.effect_time_at(R.tick_of(0))).seconds();
        let d = passed - it.effect_speed();
        assert!(d.abs() < 1e-6, "speed {speed}, reverse {reverse}, hold {hold}, hold filters {hold_filters}: off by {d}");
    }
}
