//! Render-bar segments: splitting, hashing, invalidation and cost classification.

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{ClipId, ItemId, ItemKind, Label, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

use crate::preview::{Need, Segment, audio_segments, effect_cost_ms, segment_at, video_segments};

fn add_gen(p: &mut Project, g: GeneratorSource) -> ItemId {
    let info = g.info().clone();
    p.add_item(
        &info.name.clone(),
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    )
}

fn setup() -> (Project, ItemId, ItemId, ItemId) {
    let mut p = Project::new("r");
    let matte = add_gen(
        &mut p,
        GeneratorSource::new(Generator::ColorMatte { color: [1.0, 0.0, 0.0, 1.0] }, 1920, 1080, FrameRate::FPS_24, Tick(60 * TICKS_PER_SECOND)),
    );
    let ocean = add_gen(&mut p, GeneratorSource::demo(DemoScene::OceanSunset));
    let seq = p.new_sequence("s", SequenceSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_24, ..Default::default() }, 3, 1, None);
    (p, matte, ocean, seq)
}

fn place(p: &mut Project, seq: ItemId, track: usize, item: ItemId, start_f: i64, dur_f: i64) -> ClipId {
    let r = FrameRate::FPS_24;
    let mut ti = p.make_track_item(item, TrackKind::Video, r.tick_of(start_f), TimeRange::new(Tick::ZERO, r.tick_of(dur_f)), r).unwrap();
    for e in ti.effects.iter_mut() {
        filmcraft_project::resolve_auto_points(e, (1920, 1080), (1920, 1080));
    }
    let id = ti.id;
    let t = &mut p.sequence_mut(seq).unwrap().video_tracks[track];
    t.items.push(ti);
    t.sort();
    id
}

fn add_fx(p: &mut Project, seq: ItemId, clip: ClipId, id: &str) {
    let mut inst = find_effect(id).unwrap().instance();
    filmcraft_project::resolve_auto_points(&mut inst, (1920, 1080), (1920, 1080));
    p.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1.effects.push(inst);
}

fn bounds(s: &[Segment]) -> Vec<(i64, i64)> {
    s.iter().map(|s| (s.first_frame, s.first_frame + s.frames)).collect()
}

fn by_frame(s: &[Segment], f: i64) -> String {
    segment_at(s, f).unwrap().hash.clone()
}

#[test]
fn segments_split_at_every_edit_point_and_skip_gaps() {
    let (mut p, matte, ocean, seq) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    place(&mut p, seq, 0, matte, 48, 24);
    // gap 72..96 on every track
    place(&mut p, seq, 0, ocean, 96, 24);
    place(&mut p, seq, 1, matte, 24, 48); // spans the V1 cut at 48
    let s = video_segments(&p, seq);
    assert_eq!(bounds(&s), vec![(0, 24), (24, 48), (48, 72), (96, 120)]);
    assert_eq!(s[1].clips.len(), 2, "two visible layers in 24..48");
    assert!(segment_at(&s, 80).is_none(), "gap has no segment");
    assert_eq!(segment_at(&s, 30).unwrap().first_frame, 24);
    // segments are frame-aligned ranges
    let r = FrameRate::FPS_24;
    for seg in &s {
        assert_eq!(seg.start, r.tick_of(seg.first_frame));
        assert_eq!(seg.end, r.tick_of(seg.first_frame + seg.frames));
    }
}

#[test]
fn transitions_are_their_own_segments() {
    let (mut p, matte, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    let b = place(&mut p, seq, 0, matte, 48, 48);
    let r = FrameRate::FPS_24;
    let tr = filmcraft_project::Transition {
        id: Default::default(),
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: r.tick_of(36),
        duration: r.tick_of(24),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(tr);
    let s = video_segments(&p, seq);
    assert_eq!(bounds(&s), vec![(0, 36), (36, 48), (48, 60), (60, 96)]);
    assert_eq!(s[1].clips, vec![a, b]);
    assert_eq!(s[1].need, Need::Realtime);
}

#[test]
fn editing_one_clip_invalidates_only_its_segments() {
    let (mut p, matte, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    let b = place(&mut p, seq, 0, matte, 48, 48);
    add_fx(&mut p, seq, a, "gaussian_blur");
    add_fx(&mut p, seq, b, "tint");
    let before = video_segments(&p, seq);
    // change a parameter of A's effect
    let q = p.sequence_mut(seq).unwrap();
    let (_, it) = q.find_item_mut(a).unwrap();
    it.effect_mut("gaussian_blur").unwrap().params.values_mut().next().unwrap().value = ParamValue::Float(42.0);
    let after = video_segments(&p, seq);
    assert_ne!(by_frame(&before, 10), by_frame(&after, 10), "A changed");
    assert_eq!(by_frame(&before, 60), by_frame(&after, 60), "B untouched");
    // a keyframe on B changes B only
    let q = p.sequence_mut(seq).unwrap();
    let (_, it) = q.find_item_mut(b).unwrap();
    it.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().toggle_animation(Tick(1000));
    let kf = video_segments(&p, seq);
    assert_eq!(by_frame(&after, 10), by_frame(&kf, 10));
    assert_ne!(by_frame(&after, 60), by_frame(&kf, 60));
    // sequence settings affect everything
    p.sequence_mut(seq).unwrap().settings.max_render_quality = true;
    let st = video_segments(&p, seq);
    assert_ne!(by_frame(&kf, 10), by_frame(&st, 10));
    assert_ne!(by_frame(&kf, 60), by_frame(&st, 60));
}

#[test]
fn renaming_relabelling_and_moving_keep_hashes() {
    let (mut p, matte, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    let b = place(&mut p, seq, 0, matte, 48, 48);
    add_fx(&mut p, seq, a, "tint");
    let before = video_segments(&p, seq);
    let q = p.sequence_mut(seq).unwrap();
    for it in q.video_tracks[0].items.iter_mut() {
        it.name = "renamed".into();
        it.label = Label::Mango;
        // ripple both clips 10 frames later
        it.start += FrameRate::FPS_24.tick_of(10);
    }
    let after = video_segments(&p, seq);
    assert_eq!(by_frame(&before, 0), by_frame(&after, 10), "moved segment keeps its preview");
    assert_eq!(by_frame(&before, 50), by_frame(&after, 60));
    let _ = b;
    // trimming B changes B's segment only (its frame count changed)
    let q = p.sequence_mut(seq).unwrap();
    q.find_item_mut(b).unwrap().1.duration = FrameRate::FPS_24.tick_of(40);
    let trimmed = video_segments(&p, seq);
    assert_eq!(by_frame(&after, 10), by_frame(&trimmed, 10));
    assert_ne!(by_frame(&after, 60), by_frame(&trimmed, 60));
}

#[test]
fn hashes_are_stable_across_save_and_load() {
    let (mut p, matte, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    let b = place(&mut p, seq, 1, matte, 24, 48);
    add_fx(&mut p, seq, a, "lumetri");
    add_fx(&mut p, seq, b, "gaussian_blur");
    let q = p.sequence_mut(seq).unwrap();
    let (_, it) = q.find_item_mut(b).unwrap();
    let m = it.effect_mut("motion").unwrap();
    m.params.get_mut("scale").unwrap().toggle_animation(Tick(0));
    m.params.get_mut("scale").unwrap().set_at(Tick(TICKS_PER_SECOND), ParamValue::Float(80.0));
    let before = video_segments(&p, seq);
    let loaded = Project::from_json(&p.to_json()).unwrap();
    let after = video_segments(&loaded, seq);
    assert_eq!(before, after);
    // and identical across repeated computation
    assert_eq!(video_segments(&p, seq), before);
}

#[test]
fn need_classification_none_yellow_red() {
    let (mut p, matte, _ocean, seq) = setup();
    let a = place(&mut p, seq, 0, matte, 0, 24);
    let b = place(&mut p, seq, 0, matte, 24, 24);
    let c = place(&mut p, seq, 0, matte, 48, 24);
    add_fx(&mut p, seq, b, "tint");
    for fx in ["gaussian_blur", "sharpen", "lumetri", "noise"] {
        add_fx(&mut p, seq, c, fx);
    }
    let s = video_segments(&p, seq);
    let need = |f| segment_at(&s, f).unwrap().need;
    assert_eq!(need(0), Need::None, "untouched clip matching the sequence plays natively");
    assert_eq!(need(30), Need::Realtime, "one cheap effect: yellow");
    assert_eq!(need(60), Need::Render, "four heavy effects: red ({} ms)", segment_at(&s, 60).unwrap().cost_ms);
    let _ = a;
    // a clip at a different frame size than the sequence needs scaling: yellow
    let (mut p, _m, ocean, seq) = setup();
    place(&mut p, seq, 0, ocean, 0, 24);
    let s = video_segments(&p, seq);
    let ocean_matches = p.item(ocean).unwrap().as_media().unwrap().info.video.as_ref().is_some_and(|v| v.width == 1920 && v.height == 1080);
    let want = if ocean_matches && p.item(ocean).unwrap().frame_rate() == FrameRate::FPS_24 { Need::None } else { Need::Realtime };
    assert_eq!(s[0].need, want);
}

#[test]
fn effect_tiers_are_ordered() {
    assert!(effect_cost_ms("lumetri") > effect_cost_ms("tint"));
    assert!(effect_cost_ms("tint") > effect_cost_ms("crop"));
    assert_eq!(effect_cost_ms("gaussian_blur"), effect_cost_ms("lumetri"));
}

/// Times every standard video effect on a 1080p frame (run with `--release --ignored --nocapture`)
/// to calibrate [`effect_cost_ms`].
#[test]
#[ignore]
fn effect_costs() {
    use crate::effects::{FxCtx, apply};
    let mut rows = Vec::new();
    for d in filmcraft_project::effect_defs().iter().filter(|d| d.kind == filmcraft_project::EffectKind::Video && !d.intrinsic) {
        let mut img = crate::Image::filled(1920, 1080, [0.4, 0.5, 0.6, 1.0]);
        let e = d.instance();
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "00:00:00:00",
            clip_name: "x",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };
        apply(&mut img, &e, &cx);
        let t0 = std::time::Instant::now();
        for _ in 0..3 {
            apply(&mut img, &e, &cx);
        }
        rows.push((t0.elapsed().as_secs_f64() * 1000.0 / 3.0, d.id));
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (ms, id) in rows {
        println!("{ms:8.2} ms  {id:24} tier {:.0}", effect_cost_ms(id));
    }
}

/// Put `item` on track 0 of `kind` in `seq` from frame `start_f` for `dur_f` frames.
fn place_kind(p: &mut Project, seq: ItemId, kind: TrackKind, item: ItemId, start_f: i64, dur_f: i64) -> ClipId {
    let r = FrameRate::FPS_24;
    let ti = p.make_track_item(item, kind, r.tick_of(start_f), TimeRange::new(Tick::ZERO, r.tick_of(dur_f)), r).unwrap();
    let id = ti.id;
    let t = &mut p.sequence_mut(seq).unwrap().tracks_mut(kind)[0];
    t.items.push(ti);
    t.sort();
    id
}

fn audio_hashes(p: &Project, seq: ItemId) -> Vec<String> {
    audio_segments(p, seq).into_iter().map(|g| g.hash).collect()
}

#[test]
fn a_nests_audio_previews_follow_the_sound_of_its_sequence() {
    // Inner has a picture clip and a sound clip; Outer nests Inner (picture and sound), and Top
    // nests Outer's sound
    let (mut p, matte, ocean, inner) = setup();
    let pic = place_kind(&mut p, inner, TrackKind::Video, matte, 0, 48);
    let snd = place_kind(&mut p, inner, TrackKind::Audio, ocean, 0, 48);
    let settings = p.sequence(inner).unwrap().settings.clone();
    let outer = p.new_sequence("outer", settings.clone(), 1, 1, None);
    place_kind(&mut p, outer, TrackKind::Video, inner, 24, 48);
    place_kind(&mut p, outer, TrackKind::Audio, inner, 24, 48);
    let top = p.new_sequence("top", settings, 1, 1, None);
    place_kind(&mut p, top, TrackKind::Audio, outer, 12, 72);
    let (audio, picture, deep) = (audio_hashes(&p, outer), video_segments(&p, outer), audio_hashes(&p, top));
    assert_eq!(audio.len(), 1);

    // the sound inside the nest changes: the nest's audio preview is stale, its picture is not
    p.sequence_mut(inner).unwrap().find_item_mut(snd).unwrap().1.gain_db = -12.0;
    assert_ne!(audio_hashes(&p, outer), audio, "a clip's gain inside the nest");
    assert_ne!(audio_hashes(&p, top), deep, "a clip's gain two nests down");
    assert_eq!(bounds(&video_segments(&p, outer)), bounds(&picture));
    assert_eq!(by_frame(&video_segments(&p, outer), 30), by_frame(&picture, 30), "the picture did not change");
    let (audio, deep) = (audio_hashes(&p, outer), audio_hashes(&p, top));
    // the nested sequence's track mix counts too
    p.sequence_mut(inner).unwrap().audio_tracks[0].muted = true;
    assert_ne!(audio_hashes(&p, outer), audio, "a muted track inside the nest");
    p.sequence_mut(inner).unwrap().audio_tracks[0].muted = false;
    assert_eq!(audio_hashes(&p, outer), audio);

    // the picture inside the nest changes: its audio preview stays valid
    add_fx(&mut p, inner, pic, "tint");
    assert_ne!(by_frame(&video_segments(&p, outer), 30), by_frame(&picture, 30));
    assert_eq!(audio_hashes(&p, outer), audio, "a video effect inside the nest");
    assert_eq!(audio_hashes(&p, top), deep);
}

#[test]
fn a_subclip_that_is_its_own_parent_does_not_recurse_forever() {
    let (mut p, _, ocean, seq) = setup();
    let sub = p.add_item(
        "sub",
        Label::Iris,
        ItemKind::Subclip { parent: ocean, range: TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), restrict_trims: false },
        None,
    );
    place(&mut p, seq, 0, sub, 0, 24);
    // a damaged project: the subclip names itself as its parent
    if let Some(ItemKind::Subclip { parent, .. }) = p.item_mut(sub).map(|i| &mut i.kind) {
        *parent = sub;
    }
    let s = std::thread::Builder::new().stack_size(256 << 10).spawn(move || video_segments(&p, seq).len()).unwrap().join().unwrap();
    assert_eq!(s, 1);
}

/// Two clips on V1 that meet at frame 48, with an 18 frame transition over the cut.
fn with_transition(effect: &str, blur: Option<f64>) -> (Project, ItemId) {
    let (mut p, matte, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    let b = place(&mut p, seq, 0, matte, 48, 48);
    let r = FrameRate::FPS_24;
    let mut e = find_effect(effect).unwrap().instance();
    if let Some(v) = blur {
        e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(v);
    }
    let tr = filmcraft_project::Transition {
        id: Default::default(),
        effect: e,
        start: r.tick_of(39),
        duration: r.tick_of(18),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(tr);
    (p, seq)
}

/// A transition that draws no shutter costs the same at every Blur Amount: 3D Roll blurs one picture along its roll, and
/// Plateau Wipe has a shutter only in its Perspective style with Motion Blur on.
#[test]
fn a_transition_that_draws_no_shutter_is_not_marked_for_one() {
    let cost = |effect, params: &[(&str, ParamValue)], blur| {
        let (mut p, seq) = with_transition(effect, Some(blur));
        let x = &mut p.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].effect;
        for (id, value) in params {
            x.param_mut(id).unwrap().value = value.clone();
        }
        segment_at(&video_segments(&p, seq), 45).unwrap().cost_ms
    };
    let (stepped, lift) = (("style", ParamValue::Choice(0)), ("style", ParamValue::Choice(1)));
    let (on, off) = (("blur_enabled", ParamValue::Bool(true)), ("blur_enabled", ParamValue::Bool(false)));
    for (effect, params) in [("roll_3d", vec![]), ("plateau_wipe", vec![lift.clone(), off]), ("plateau_wipe", vec![stepped, on.clone()])] {
        assert_eq!(cost(effect, &params, 60.0), cost(effect, &params, 0.0), "{effect} {params:?}");
    }
    let lifted = [lift, on];
    assert!(cost("plateau_wipe", &lifted, 60.0) > cost("plateau_wipe", &lifted, 0.0), "the shutter that is drawn counts");
}

/// One clip with the Transform effect, its own shutter on or off.
fn with_transform(shutter: bool) -> (Project, ItemId) {
    let (mut p, _, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    add_fx(&mut p, seq, a, "transform");
    let q = p.sequence_mut(seq).unwrap();
    let (_, it) = q.find_item_mut(a).unwrap();
    it.effect_mut("transform").unwrap().params.get_mut("shutter_override").unwrap().value = ParamValue::Bool(shutter);
    (p, seq)
}

#[test]
fn previews_drawn_with_the_old_blur_are_not_reused() {
    // The hashes these segments get without the shutter blur. Its motion blur was a few copies of the picture, so
    // a preview file with one of the first two names holds the old look.
    const PUSH_AT_50: &str = "ce92ca15442955056ed8f924eabd05ae";
    const TRANSFORM_SHUTTER: &str = "567db25e6016ec9285a6464e78e44a60";
    const PUSH_AT_0: &str = "8a210f1a684f53fd3546c343690ddf9f";
    const DISSOLVE: &str = "8a1471b90810e5a44e15f6a4de03593c";
    const TRANSFORM_SHUTTER_OFF: &str = "dd921118f17039810b9bf56c90cd06ef";
    const TRANSFORM_PLAIN: &str = "ed4d39d6f6d85057c36b208c4066b169";
    let hash = |(p, seq): (Project, ItemId), f: i64| by_frame(&video_segments(&p, seq), f);
    assert_ne!(hash(with_transition("push", Some(50.0)), 45), PUSH_AT_50, "a blurred Push");
    assert_ne!(hash(with_transform(true), 10), TRANSFORM_SHUTTER, "Transform with its shutter on");
    assert_eq!(hash(with_transition("push", Some(0.0)), 45), PUSH_AT_0, "a Push without blur draws as before");
    assert_eq!(hash(with_transition("cross_dissolve", None), 45), DISSOLVE, "a transition without blur draws as before");
    assert_eq!(hash(with_transform(false), 10), TRANSFORM_PLAIN, "Transform without its shutter draws as before");
    // an effect that is switched off is not drawn: its hash says only that it is off
    let switched_off = |shutter: bool| {
        let (mut p, seq) = with_transform(shutter);
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].effect_mut("transform").unwrap().enabled = false;
        (p, seq)
    };
    assert_eq!(hash(switched_off(true), 10), TRANSFORM_SHUTTER_OFF, "a switched off Transform draws as before");
}

#[test]
fn a_blurred_transition_drawn_on_the_cpu_is_marked_for_rendering() {
    let seg = |(p, seq): (Project, ItemId)| segment_at(&video_segments(&p, seq), 45).unwrap().clone();
    // Slide is drawn on the CPU: 18 frames at 1920 px take about 160 samples a pixel (0.4 s a frame).
    let (sharp, blurred) = (seg(with_transition("slide", Some(0.0))), seg(with_transition("slide", Some(50.0))));
    assert!(blurred.cost_ms > sharp.cost_ms * 5.0, "blurred {} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
    assert_eq!(blurred.need, Need::Render);
    // Push is drawn on the GPU, about 8 ms a frame at the same count: its estimate stays.
    assert_eq!(seg(with_transition("push", Some(50.0))).cost_ms, seg(with_transition("push", Some(0.0))).cost_ms);
}

#[test]
fn a_blurred_push_is_marked_for_rendering_where_the_cpu_draws_it() {
    let cost = |blur: f64, wide: bool| {
        let (mut p, seq) = with_transition("push", Some(blur));
        p.sequence_mut(seq).unwrap().settings.color.wide_gamut = wide;
        segment_at(&video_segments(&p, seq), 45).unwrap().clone()
    };
    let (sharp, blurred) = (cost(0.0, true), cost(50.0, true));
    assert!(blurred.cost_ms > sharp.cost_ms * 5.0, "a wide-gamut sequence is drawn on the CPU: {} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
    assert_eq!(blurred.need, Need::Render);
    assert_eq!(cost(50.0, false).need, Need::Realtime, "the GPU draws this one");
}

#[test]
fn a_blurred_push_is_marked_for_rendering_under_a_transition_the_cpu_draws() {
    let cost = |blur: f64| {
        let (mut p, seq) = with_transition("push", Some(blur));
        let q = p.sequence_mut(seq).unwrap();
        let mut over = q.video_tracks[0].clone();
        for item in &mut over.items {
            item.id = ClipId(item.id.0 + 1000);
        }
        for tr in &mut over.transitions {
            tr.effect = find_effect("slide").unwrap().instance();
            tr.effect.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
            (tr.from, tr.to) = (tr.from.map(|c| ClipId(c.0 + 1000)), tr.to.map(|c| ClipId(c.0 + 1000)));
        }
        (q.video_tracks[1].items, q.video_tracks[1].transitions) = (over.items, over.transitions);
        segment_at(&video_segments(&p, seq), 45).unwrap().clone()
    };
    let (sharp, blurred) = (cost(0.0), cost(50.0));
    assert!(blurred.cost_ms > sharp.cost_ms + 200.0, "the Slide sends the whole frame to the CPU: {} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
}

#[test]
fn a_blurred_push_is_marked_for_rendering_when_the_cpu_takes_over_during_it() {
    let cost = |blur: f64| {
        let (mut p, seq) = with_transition("push", Some(blur));
        let r = FrameRate::FPS_24;
        let kind = ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate: r, duration: r.tick_of(96) };
        let layer = p.add_item("Adjustment Layer", Label::Iris, kind, None);
        let id = place(&mut p, seq, 1, layer, 0, 96);
        // opaque, which the GPU draws, when the segment of frames 39 to 48 begins, and no longer when it ends
        let (_, it) = p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap();
        let (full, half) = (it.effect_time_at(r.tick_of(41)), it.effect_time_at(r.tick_of(46)));
        let opacity = it.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap();
        opacity.put_keyframe(full, ParamValue::Float(100.0));
        opacity.put_keyframe(half, ParamValue::Float(50.0));
        segment_at(&video_segments(&p, seq), 45).unwrap().clone()
    };
    let (sharp, blurred) = (cost(0.0), cost(50.0));
    assert!(blurred.cost_ms > sharp.cost_ms + 200.0, "{} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
}

/// The GPU draws all of the blurred Push but the one frame in which the layer over it is not opaque.
#[test]
fn a_blurred_push_under_an_adjustment_that_dips_for_one_frame_is_marked_for_rendering() {
    let cost = |dip: f64| {
        let (mut p, seq) = with_transition("push", Some(50.0));
        let r = FrameRate::FPS_24;
        let kind = ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate: r, duration: r.tick_of(96) };
        let layer = p.add_item("Adjustment Layer", Label::Iris, kind, None);
        let id = place(&mut p, seq, 1, layer, 0, 96);
        let (_, it) = p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap();
        let keys = [(42, 100.0), (43, dip), (44, 100.0)].map(|(f, v)| (it.effect_time_at(r.tick_of(f)), v));
        let opacity = it.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap();
        for (at, v) in keys {
            opacity.put_keyframe(at, ParamValue::Float(v));
        }
        segment_at(&video_segments(&p, seq), 45).unwrap().cost_ms
    };
    let (dips, opaque) = (cost(50.0), cost(100.0));
    assert!(dips > opaque + 200.0, "{dips} ms, opaque throughout {opaque} ms");
}

/// The layer covers the whole frame at frames 39 and 47, a whole turn apart, and not between them.
#[test]
fn a_blurred_push_under_an_adjustment_that_turns_is_marked_for_rendering() {
    let cost = |turn: f64| {
        let (mut p, seq) = with_transition("push", Some(50.0));
        let r = FrameRate::FPS_24;
        let kind = ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate: r, duration: r.tick_of(96) };
        let layer = p.add_item("Adjustment Layer", Label::Iris, kind, None);
        let id = place(&mut p, seq, 1, layer, 0, 96);
        let (_, it) = p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap();
        let keys = [(31, -turn), (63, 3.0 * turn)].map(|(f, v)| (it.effect_time_at(r.tick_of(f)), v));
        let rotation = it.effect_mut("motion").unwrap().params.get_mut("rotation").unwrap();
        for (at, v) in keys {
            rotation.put_keyframe(at, ParamValue::Float(v));
        }
        segment_at(&video_segments(&p, seq), 45).unwrap().cost_ms
    };
    let (turns, still) = (cost(360.0), cost(0.0));
    assert!(turns > still + 200.0, "{turns} ms, standing still {still} ms");
}

#[test]
fn a_nest_with_a_blurred_transition_is_marked_for_rendering() {
    let cost = |blur: f64| {
        let (mut p, inner) = with_transition("slide", Some(blur));
        let outer = p.new_sequence("Outer", SequenceSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
        place(&mut p, outer, 0, inner, 0, 96);
        segment_at(&video_segments(&p, outer), 45).unwrap().clone()
    };
    let (sharp, blurred) = (cost(0.0), cost(50.0));
    assert!(blurred.cost_ms > sharp.cost_ms * 5.0, "blurred {} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
    assert_eq!(blurred.need, Need::Render);
}

/// Block Motion and Motion Camera draw a real shutter like the other transitions, so their samples count too. (Block
/// Motion took four copies at most and Motion Camera blurred each picture once, whatever the shutter.)
#[test]
fn block_motion_and_motion_camera_are_marked_for_their_blur_samples() {
    let seg = |effect, blur| {
        let (p, seq) = with_transition(effect, Some(blur));
        segment_at(&video_segments(&p, seq), 45).unwrap().clone()
    };
    for effect in ["block_motion", "motion_camera"] {
        let (sharp, blurred) = (seg(effect, 0.0), seg(effect, 50.0));
        assert!(blurred.cost_ms > sharp.cost_ms, "{effect}: blurred {} ms, sharp {} ms", blurred.cost_ms, sharp.cost_ms);
        assert_eq!(blurred.need, Need::Render, "{effect}");
    }
}

#[test]
fn a_fast_transform_with_its_own_shutter_is_marked_for_rendering() {
    let cost = |shutter: bool, pixels: f64| {
        let (mut p, seq) = with_transform(shutter);
        let q = p.sequence_mut(seq).unwrap();
        let it = &mut q.video_tracks[0].items[0];
        let (from, to) = (it.effect_time_at(it.start), it.effect_time_at(it.end()));
        let position = it.effect_mut("transform").unwrap().params.get_mut("position").unwrap();
        position.put_keyframe(from, ParamValue::Vec2(filmcraft_geom::Vec2::new(0.0, 540.0)));
        position.put_keyframe(to, ParamValue::Vec2(filmcraft_geom::Vec2::new(pixels, 540.0)));
        segment_at(&video_segments(&p, seq), 10).unwrap().clone()
    };
    // 48 frames with half a frame of shutter: 150 pixels of smear, and 2
    let (fast, slow, off) = (cost(true, 14_400.0), cost(true, 192.0), cost(false, 14_400.0));
    assert!(fast.cost_ms > off.cost_ms + 200.0, "fast {} ms, no shutter {} ms", fast.cost_ms, off.cost_ms);
    assert_eq!(fast.need, Need::Render);
    assert_eq!(slow.cost_ms, off.cost_ms, "a slow move takes no more samples than the estimate holds");
}

/// Only the frames at its keyframes show a move that is over in a few frames.
#[test]
fn a_transform_that_moves_for_two_frames_is_marked_for_them() {
    // (speed, reversed) of the clip
    for (speed, reverse) in [(1.0, false), (2.0, false), (1.0, true)] {
        let cost = |aside: f64| {
            let (mut p, seq) = with_transform(true);
            let it = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
            (it.speed, it.reverse) = (speed, reverse);
            let frame = |f: i64| it.effect_time_at(it.start + FrameRate::FPS_24.tick_of(f));
            let keys = [(frame(1), 960.0), (frame(2), aside), (frame(3), 960.0)];
            let position = it.effect_mut("transform").unwrap().params.get_mut("position").unwrap();
            for (at, x) in keys {
                position.put_keyframe(at, ParamValue::Vec2(filmcraft_geom::Vec2::new(x, 540.0)));
            }
            segment_at(&video_segments(&p, seq), 10).unwrap().cost_ms
        };
        // 640 pixels a frame and half a frame of shutter: 320 pixels of smear
        let (moves, still) = (cost(1600.0), cost(960.0));
        assert!(moves > still + 200.0, "speed {speed}, reversed {reverse}: {moves} ms, standing still {still} ms");
    }
}

#[test]
fn a_transform_on_a_small_picture_is_measured_at_its_own_size() {
    let cost = |width: u32, height: u32| {
        let (mut p, seq) = with_transform(true);
        let small =
            add_gen(&mut p, GeneratorSource::new(Generator::ColorMatte { color: [1.0; 4] }, width, height, FrameRate::FPS_24, Tick(60 * TICKS_PER_SECOND)));
        let it = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        it.item = small;
        let (from, to) = (it.effect_time_at(it.start), it.effect_time_at(it.end()));
        let params = &mut it.effect_mut("transform").unwrap().params;
        for point in ["anchor", "position"] {
            let middle = filmcraft_geom::Vec2::new(f64::from(width) / 2.0, f64::from(height) / 2.0);
            params.get_mut(point).unwrap().value = ParamValue::Vec2(middle);
        }
        let rotation = params.get_mut("rotation").unwrap();
        rotation.put_keyframe(from, ParamValue::Float(0.0));
        rotation.put_keyframe(to, ParamValue::Float(160.0));
        segment_at(&video_segments(&p, seq), 10).unwrap().cost_ms
    };
    // 160 degrees over 48 frames, half a frame of shutter: a corner 1100 px out smears 32 px, one 184 px out 5
    let (small, full) = (cost(320, 180), cost(1920, 1080));
    assert!(full > small + 50.0, "full size {full} ms, small {small} ms");
}

/// One clip of 48 frames with `effect` on it, its Motion Blur at `blur` percent.
fn with_blurred_fx(effect: &str, blur: f64) -> (Project, ItemId) {
    let (mut p, _, ocean, seq) = setup();
    let a = place(&mut p, seq, 0, ocean, 0, 48);
    add_fx(&mut p, seq, a, effect);
    let q = p.sequence_mut(seq).unwrap();
    let (_, it) = q.find_item_mut(a).unwrap();
    it.effect_mut(effect).unwrap().params.get_mut("motion_blur").unwrap().value = ParamValue::Float(blur);
    (p, seq)
}

#[test]
fn previews_drawn_with_the_copies_of_four_more_blurs_are_not_reused() {
    // The hashes these segments had while Block Motion, Motion Camera, Move and Camera Shake drew their blur as a
    // few copies of the picture: a preview file with one of the first four names holds that look.
    const BLOCK_MOTION_AT_50: &str = "8c1e69a689cb243d5f8f4767b94dec09";
    const MOTION_CAMERA_AT_50: &str = "71c044f51e4c6c5177006f5b4e162a91";
    const MOVE_AT_50: &str = "830d347c7738fc2fe8c7eac0cf7b03e3";
    const CAMERA_SHAKE_AT_50: &str = "38b2c49d51d9fb3305fbed4ec77a8874";
    const BLOCK_MOTION_AT_0: &str = "215bc960ce7b90249c6a2e4d9cf44708";
    const MOVE_AT_0: &str = "4de2e5bf9abb36062c2d987312a56384";
    const CAMERA_SHAKE_AT_0: &str = "6078b3c4bfadd5b56ce132578e89eedb";
    let hash = |(p, seq): (Project, ItemId), f: i64| by_frame(&video_segments(&p, seq), f);
    assert_ne!(hash(with_transition("block_motion", Some(50.0)), 45), BLOCK_MOTION_AT_50, "a blurred Block Motion");
    assert_ne!(hash(with_transition("motion_camera", Some(50.0)), 45), MOTION_CAMERA_AT_50, "a blurred Motion Camera");
    assert_ne!(hash(with_blurred_fx("move", 50.0), 10), MOVE_AT_50, "a blurred Move");
    assert_ne!(hash(with_blurred_fx("camera_shake", 50.0), 10), CAMERA_SHAKE_AT_50, "a blurred Camera Shake");
    assert_eq!(hash(with_transition("block_motion", Some(0.0)), 45), BLOCK_MOTION_AT_0, "a Block Motion without blur draws as before");
    assert_eq!(hash(with_blurred_fx("move", 0.0), 10), MOVE_AT_0, "a Move without blur draws as before");
    assert_eq!(hash(with_blurred_fx("camera_shake", 0.0), 10), CAMERA_SHAKE_AT_0, "a Camera Shake without blur draws as before");
}

#[test]
fn a_fast_blurred_move_is_marked_for_rendering() {
    let cost = |blur: f64, pixels: f64| {
        let (mut p, seq) = with_blurred_fx("move", blur);
        let it = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        let e = it.effect_mut("move").unwrap();
        e.params.get_mut("from").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(-pixels, 0.0));
        e.params.get_mut("easing").unwrap().value = ParamValue::Choice(0);
        segment_at(&video_segments(&p, seq), 10).unwrap().clone()
    };
    // 48 frames with half a frame of shutter: 150 pixels of smear, and 2
    let (fast, slow, off) = (cost(50.0, 14_400.0), cost(50.0, 192.0), cost(0.0, 14_400.0));
    assert!(fast.cost_ms > off.cost_ms * 5.0, "fast {} ms, no blur {} ms", fast.cost_ms, off.cost_ms);
    assert_eq!(fast.need, Need::Render);
    assert_eq!(slow.cost_ms, off.cost_ms, "a slow move takes no more samples than the estimate holds");
}

/// An adjustment layer's Move has no clip length in the renderer, so it draws one sample whatever its Motion Blur.
#[test]
fn a_blurred_move_on_an_adjustment_layer_costs_no_samples_it_does_not_draw() {
    let cost = |blur: f64| {
        let (mut p, _, ocean, seq) = setup();
        place(&mut p, seq, 0, ocean, 0, 48);
        let r = FrameRate::FPS_24;
        let kind = ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate: r, duration: r.tick_of(48) };
        let layer = p.add_item("Adjustment Layer", Label::Iris, kind, None);
        let id = place(&mut p, seq, 1, layer, 0, 48);
        add_fx(&mut p, seq, id, "move");
        let (_, it) = p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap();
        let e = it.effect_mut("move").unwrap();
        e.params.get_mut("from").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(-14_400.0, 0.0));
        e.params.get_mut("easing").unwrap().value = ParamValue::Choice(0);
        e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(blur);
        segment_at(&video_segments(&p, seq), 10).unwrap().cost_ms
    };
    let (blurred, off) = (cost(50.0), cost(0.0));
    assert_eq!(blurred, off, "blurred {blurred} ms, no blur {off} ms");
}

#[test]
fn a_hard_blurred_camera_shake_is_marked_for_its_samples() {
    let cost = |blur: f64| {
        let (mut p, seq) = with_blurred_fx("camera_shake", blur);
        let it = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        let e = it.effect_mut("camera_shake").unwrap();
        e.params.get_mut("amount").unwrap().value = ParamValue::Float(400.0);
        e.params.get_mut("frequency").unwrap().value = ParamValue::Float(12.0);
        segment_at(&video_segments(&p, seq), 10).unwrap().cost_ms
    };
    let (blurred, off) = (cost(100.0), cost(0.0));
    assert!(blurred > off, "blurred {blurred} ms, no blur {off} ms");
}
