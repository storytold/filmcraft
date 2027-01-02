//! Render-bar segments: splitting, hashing, invalidation and cost classification.

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{
    ClipId, ItemId, ItemKind, Label, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, TimeInterpolation, TrackKind, find_effect,
};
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

/// One clip of a `size` picture at `rate` in a 1920x1080 sequence of 24 fps, scaled to fill it, set to `method` and
/// then changed by `change`.
fn smoothed_clip(
    size: (u32, u32),
    rate: FrameRate,
    method: TimeInterpolation,
    change: impl FnOnce(&mut filmcraft_project::TrackItem),
) -> (Project, ItemId, ItemId) {
    let (mut p, _, _, seq) = setup();
    let item = add_gen(&mut p, GeneratorSource::new(Generator::ColorMatte { color: [0.0, 1.0, 0.0, 1.0] }, size.0, size.1, rate, Tick(60 * TICKS_PER_SECOND)));
    let id = place(&mut p, seq, 0, item, 0, 48);
    let (_, clip) = p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap();
    clip.time_interpolation = method;
    let fit = (1920.0 / f64::from(size.0)).min(1080.0 / f64::from(size.1)) * 100.0;
    clip.effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(fit);
    change(clip);
    (p, seq, item)
}

const HD: (u32, u32) = (1920, 1080);
const UHD: (u32, u32) = (3840, 2160);

fn only_segment((p, seq, _): (Project, ItemId, ItemId)) -> Segment {
    video_segments(&p, seq).remove(0)
}

#[test]
fn a_clip_that_needs_in_between_frames_costs_what_they_take() {
    use TimeInterpolation::{FrameBlending, FrameSampling, OpticalFlow};
    let of = |size, method| only_segment(smoothed_clip(size, FrameRate::FPS_30, method, |_| {}));
    let (whole, blended, flowed) = (of(HD, FrameSampling), of(HD, FrameBlending), of(HD, OpticalFlow));
    assert!(whole.cost_ms < blended.cost_ms && blended.cost_ms < flowed.cost_ms, "{} {} {}", whole.cost_ms, blended.cost_ms, flowed.cost_ms);
    assert!(of(UHD, OpticalFlow).cost_ms > flowed.cost_ms, "more pixels to make");
    // the movement of an upright picture is looked for on more pixels than that of a lying one of the same size
    assert!(of((1080, 1920), OpticalFlow).cost_ms > flowed.cost_ms);
    // a heavy one is marked for rendering, the same clip on whole frames is not
    assert_eq!(of(UHD, OpticalFlow).need, Need::Render);
    assert_ne!(of(UHD, FrameSampling).need, Need::Render);
}

#[test]
fn a_smoothed_clip_inside_a_nest_is_costed_too() {
    let nest = |method| {
        let (mut p, inner, _) = smoothed_clip(HD, FrameRate::FPS_30, method, |_| {});
        let outer = p.new_sequence("o", SequenceSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
        place(&mut p, outer, 0, inner, 0, 48);
        video_segments(&p, outer)[0].cost_ms
    };
    assert!(nest(TimeInterpolation::OpticalFlow) > nest(TimeInterpolation::FrameSampling));
}

#[test]
fn a_clip_that_shows_whole_frames_costs_what_it_did() {
    use TimeInterpolation::{FrameSampling, OpticalFlow};
    let cost = |rate, method, change: fn(&mut filmcraft_project::TrackItem)| only_segment(smoothed_clip(UHD, rate, method, change)).cost_ms;
    // at the sequence's own rate every frame falls on a source frame
    assert_eq!(cost(FrameRate::FPS_24, OpticalFlow, |_| {}), cost(FrameRate::FPS_24, FrameSampling, |_| {}));
    // two source frames for each sequence frame: every one falls on a source frame
    assert_eq!(cost(FrameRate::new(48, 1), OpticalFlow, |_| {}), cost(FrameRate::new(48, 1), FrameSampling, |_| {}));
    // a held frame is one picture
    let hold: fn(&mut filmcraft_project::TrackItem) = |c| c.frame_hold = Some(Tick::ZERO);
    assert_eq!(cost(FrameRate::FPS_30, OpticalFlow, hold), cost(FrameRate::FPS_30, FrameSampling, hold));
    // at half speed the sequence's own rate needs in-between frames
    let slow: fn(&mut filmcraft_project::TrackItem) = |c| c.speed = 0.5;
    assert!(cost(FrameRate::FPS_24, OpticalFlow, slow) > cost(FrameRate::FPS_24, FrameSampling, slow));
}

/// The cost of a nest, shown in a sequence of `outer` fps, of one [`smoothed_clip`].
fn nested_cost(outer: FrameRate, rate: FrameRate, method: TimeInterpolation, change: fn(&mut filmcraft_project::TrackItem)) -> f64 {
    let (mut p, inner, _) = smoothed_clip(HD, rate, method, change);
    let top = p.new_sequence("o", SequenceSettings { width: 1920, height: 1080, frame_rate: outer, ..Default::default() }, 1, 1, None);
    place(&mut p, top, 0, inner, 0, 48);
    video_segments(&p, top)[0].cost_ms
}

#[test]
fn a_disabled_clip_inside_a_nest_costs_nothing() {
    use TimeInterpolation::{FrameSampling, OpticalFlow};
    let off: fn(&mut filmcraft_project::TrackItem) = |c| c.enabled = false;
    let of = |method, change| nested_cost(FrameRate::FPS_24, FrameRate::FPS_30, method, change);
    assert_eq!(of(OpticalFlow, off), of(FrameSampling, off));
    assert!(of(OpticalFlow, off) < of(FrameSampling, |_| {}));
}

#[test]
fn a_nest_is_read_at_the_rate_of_the_sequence_that_shows_it() {
    use TimeInterpolation::{FrameSampling, OpticalFlow};
    let of = |outer, rate, method| nested_cost(outer, rate, method, |_| {});
    let fast = FrameRate::new(48, 1);
    // two frames for each frame of the nest, but not a whole number for each frame shown at 30
    assert!(of(FrameRate::FPS_30, fast, OpticalFlow) > of(FrameRate::FPS_30, fast, FrameSampling));
    assert_eq!(of(FrameRate::FPS_24, fast, OpticalFlow), of(FrameRate::FPS_24, fast, FrameSampling));
    // at 100 % and the nest's own rate the renderer mixes nothing, whatever shows the nest
    assert_eq!(of(FrameRate::FPS_30, FrameRate::FPS_24, OpticalFlow), of(FrameRate::FPS_30, FrameRate::FPS_24, FrameSampling));
}

#[test]
fn a_reversed_clip_on_whole_steps_still_mixes_two_frames() {
    use TimeInterpolation::{FrameBlending, FrameSampling, OpticalFlow};
    let reversed: fn(&mut filmcraft_project::TrackItem) = |c| c.reverse = true;
    let of = |rate, method| only_segment(smoothed_clip(HD, rate, method, reversed)).cost_ms;
    let fast = FrameRate::new(48, 1);
    assert!(of(fast, FrameBlending) > of(fast, FrameSampling));
    assert_eq!(of(fast, OpticalFlow), of(fast, FrameBlending));
    assert_eq!(of(FrameRate::FPS_24, OpticalFlow), of(FrameRate::FPS_24, FrameSampling));
}

/// `cargo test -p filmcraft-render --release -- --ignored interpolation_times --nocapture`: what an in-between frame
/// costs, by the size it is made at. The estimate's Optical Flow numbers come from here.
#[test]
#[ignore = "a measurement, not a check"]
fn interpolation_times() {
    // detail that has moved a few pixels
    let picture = |w: usize, h: usize, shift: usize| {
        let mut img = crate::Image::new(w, h);
        for (i, p) in img.px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = ((i % w) + shift, i / w);
            let v = (((x / 7) ^ (y / 5)) % 17) as f32 / 17.0;
            *p = [v, v * 0.8, 1.0 - v, 1.0];
        }
        img
    };
    // the fastest of fifteen: what else the machine does only makes a frame slower
    let fastest = |run: &dyn Fn()| {
        (0..15)
            .map(|_| {
                let start = std::time::Instant::now();
                run();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .fold(f64::MAX, f64::min)
    };
    for (w, h) in [(960, 540), (540, 960), (1920, 1080), (1080, 1920), (3840, 2160), (2160, 3840)] {
        let (a, b) = (picture(w, h, 0), picture(w, h, 12));
        let flow = fastest(&|| {
            std::hint::black_box(crate::flow::interpolate(&a, &b, 0.4));
        });
        let blend = fastest(&|| {
            std::hint::black_box(a.clone().lerp(&b, 0.4));
        });
        let work = w.div_ceil(crate::flow::WORK_W);
        println!("{w}x{h}: flow {flow:.1} ms (worked on at {}x{}), blend {blend:.1} ms", w.div_ceil(work), h.div_ceil(work));
    }
}
