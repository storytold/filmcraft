use serde_json::json;

use crate::Session;
use filmcraft_geom::Vec2;
use filmcraft_project::{ItemId, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Mean brightness of row `y` of a rendered frame (red + green).
fn row(f: &filmcraft_render::Image, y: usize) -> f32 {
    (0..f.w).map(|x| f.px[(y * f.w + x) * 4] + f.px[(y * f.w + x) * 4 + 1]).sum::<f32>() / f.w as f32
}

/// Auto Reframe Sequence (#1564): a 9:16 copy of the demo's 16:9 edit whose clips fill the tall
/// frame (the effect alone left them letterboxed), in one undo step, the original untouched.
#[test]
fn auto_reframe_sequence_fills_a_vertical_copy() {
    let mut s = demo();
    let source = s.state.active_sequence.unwrap();
    let before = s.active_sequence().unwrap().clone();
    assert_eq!((before.settings.width, before.settings.height), (1920, 1080));
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    let letterboxed = s.render_program(0.25).unwrap();
    let r = s.execute("sequence.autoReframe", json!({"aspect": "9:16", "motion": "faster"})).unwrap();
    let id = ItemId(r["sequence"].as_u64().unwrap());
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1080), Some(1920)), "{r}");
    assert_ne!(id, source);
    assert_eq!(s.state.active_sequence, Some(id), "the new sequence opens");
    // and its Timeline is shown, even when the panel was closed (#2453 review)
    assert!(s.drain_events().contains(&crate::Event::OpenSequence(id)));
    assert!(s.project.item(id).unwrap().name.ends_with("Vertical 9x16"), "{r}");
    assert_eq!(s.project.sequence(source).unwrap(), &before, "the original is untouched");

    // every video clip with a picture of its own is rescaled; one that filled the old frame covers
    // the new one with Auto Reframe at 9:16, faster, and a picture-in-picture shows whole, without it
    let q = s.active_sequence().unwrap().clone();
    let (mut covering, mut insets) = (0, 0);
    for it in q.all_tracks().filter(|t| t.kind == TrackKind::Video).flat_map(|t| &t.items) {
        let old = before.find_item(it.id).unwrap().1;
        if it.graphic.is_some() || s.project.source_par(it.item).is_none() {
            assert_eq!(it, old, "{} has no picture of its own", it.name);
            continue;
        }
        assert!(!it.scale_to_frame);
        let scale = |it: &TrackItem| it.effect("motion").map_or(100.0, |m| m.f64_at("scale", Tick::ZERO));
        let fx = it.effect("auto_reframe");
        if fx.is_some() {
            covering += 1;
        } else {
            insets += 1;
        }
        if let Some(e) = fx {
            assert_eq!(e.param("aspect").map(|p| p.value.clone()), Some(ParamValue::Choice(1)), "{}", it.name);
            assert_eq!(e.param("preset").map(|p| p.value.clone()), Some(ParamValue::Choice(2)), "{}", it.name);
        }
        if s.project.source_size(it.item) == Some((1920, 1080)) && !old.scale_to_frame {
            let k = if fx.is_some() { 1920.0 / 1080.0 } else { 1080.0 / 1920.0 };
            assert_eq!(fx.is_some(), scale(old) >= 100.0, "{}", it.name);
            assert!((scale(it) - scale(old) * k).abs() < 0.01, "{}: {} → {}", it.name, scale(old), scale(it));
        }
    }
    assert_eq!(r["clips"].as_u64(), Some(covering + insets), "{r}");
    assert!(covering >= 4 && insets >= 1, "{covering} covering, {insets} insets");

    // the picture reaches the top of the tall frame: the 16:9 edit in a 9:16 frame would be black there
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    let tall = s.render_program(0.25).unwrap();
    assert_eq!((tall.w, tall.h), (270, 480));
    assert!(row(&tall, 2) > 0.005 && row(&tall, tall.h - 3) > 0.005, "top {} bottom {}", row(&tall, 2), row(&tall, tall.h - 3));
    assert!(row(&letterboxed, letterboxed.h / 2) > 0.05);

    // one undo step removes it
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(id).is_none());
    s.execute("edit.redo", json!({})).unwrap();
    assert!(s.project.sequence(id).is_some());
}

#[test]
fn auto_reframe_sizes_and_refusals() {
    let mut s = demo();
    let source = s.state.active_sequence.unwrap();
    for (aspect, size) in [("1:1", (1080, 1080)), ("4:5", (1080, 1350)), ("16:9", (1920, 1080))] {
        let r = s.execute("sequence.autoReframe", json!({"sequence": source.0, "aspect": aspect, "name": format!("Cut {aspect}")})).unwrap();
        let q = s.project.sequence(ItemId(r["sequence"].as_u64().unwrap())).unwrap();
        assert_eq!((q.settings.width, q.settings.height), size, "{aspect}");
        assert_eq!(s.project.item(ItemId(r["sequence"].as_u64().unwrap())).unwrap().name, format!("Cut {aspect}"));
        s.active_sequence().unwrap().check().unwrap();
    }
    for bad in [json!({"aspect": "2:1"}), json!({"aspect": "9:16", "motion": "sideways"}), json!({"sequence": 999_999, "aspect": "1:1"})] {
        assert!(s.execute("sequence.autoReframe", bad.clone()).is_err(), "{bad}");
    }
}

/// #2453 review: a picture that didn't fill the old frame (a 3:2 still and a portrait phone clip,
/// both with Scale to Frame Size in the 16:9 sequence) is scaled to cover the new one, not carried
/// over with its letterbox.
#[test]
fn letterboxed_pictures_are_scaled_to_cover_the_new_frame() {
    let dir = crate::media_test_util::tmp_dir("reframe-letterbox");
    let mut s = demo();
    let mut items = Vec::new();
    for (name, w, h) in [("still.png", 3000u32, 2000u32), ("portrait.png", 1080, 1920)] {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 120, 40, 255])).save(&path).unwrap();
        let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        items.push(ItemId(r["items"][0].as_u64().unwrap()));
    }
    let mut clips = Vec::new();
    for (k, item) in items.iter().enumerate() {
        s.execute("source.open", json!({"item": item.0})).unwrap();
        s.execute("playhead.set", json!({"seconds": 300.0 + 10.0 * k as f64})).unwrap();
        s.execute("source.overwrite", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        let at = s.playhead();
        let clip = q.video_tracks[0].items.iter().find(|c| c.item == *item && c.start <= at).unwrap().id;
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        s.execute("clip.scaleToFrameSize", json!({})).unwrap();
        // placing a picture larger than the frame already fitted it with its Scale
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "scale", "value": 100.0})).unwrap();
        assert!(s.active_sequence().unwrap().find_item(clip).unwrap().1.scale_to_frame);
        clips.push(clip);
    }
    let r = s.execute("sequence.autoReframe", json!({"aspect": "9:16"})).unwrap();
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1080), Some(1920)), "{r}");
    let q = s.active_sequence().unwrap().clone();
    assert_eq!(clips.len(), 2);
    for item in &items {
        let it = q.all_tracks().flat_map(|t| &t.items).find(|c| c.item == *item).unwrap();
        let (w, h) = s.project.source_size(*item).unwrap();
        let cover = (1080.0 / f64::from(w)).max(1920.0 / f64::from(h));
        let scale = it.effect("motion").unwrap().f64_at("scale", Tick::ZERO) / 100.0;
        assert!((scale - cover).abs() < 1e-6, "{}x{}: scale {scale}, covering the 9:16 frame takes {cover}", w, h);
    }
}

/// #2453 review: a portrait picture-in-picture keeps its share of the frame (it used to shrink to a
/// third of it), and a non-uniform stretch survives the cover adjustment.
#[test]
fn picture_in_picture_and_stretch_survive_a_reframe() {
    let dir = crate::media_test_util::tmp_dir("reframe-pip");
    let mut s = demo();
    let mut clips = Vec::new();
    for (name, w, h) in [("portrait.png", 1080u32, 1920u32), ("still.png", 3000, 2000)] {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 120, 40, 255])).save(&path).unwrap();
        let item = ItemId(s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
        s.execute("source.open", json!({"item": item.0})).unwrap();
        s.execute("playhead.set", json!({"seconds": 400.0 + 10.0 * clips.len() as f64})).unwrap();
        s.execute("source.overwrite", json!({})).unwrap();
        let at = s.playhead();
        let clip = s.active_sequence().unwrap().video_tracks[0].items.iter().find(|c| c.item == item && c.start <= at).unwrap().id;
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        s.execute("clip.scaleToFrameSize", json!({})).unwrap();
        clips.push(item);
    }
    let (portrait, still) = (clips[0], clips[1]);
    let set = |s: &mut Session, item: ItemId, param: &str, value: f64| {
        let clip = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).find(|c| c.item == item).unwrap().id;
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": param, "value": value})).unwrap();
    };
    set(&mut s, portrait, "scale", 50.0);
    set(&mut s, still, "scale", 100.0);
    set(&mut s, still, "scale_width", 110.0);
    s.execute("sequence.autoReframe", json!({"aspect": "9:16"})).unwrap();
    let q = s.active_sequence().unwrap().clone();
    let motion = |item: ItemId, param: &str| {
        let it = q.all_tracks().flat_map(|t| &t.items).find(|c| c.item == item).unwrap();
        it.effect("motion").unwrap().f64_at(param, Tick::ZERO)
    };
    // half the old frame's height, fitted: half the new frame's height, which it fits at 100 %
    assert!((motion(portrait, "scale") - 50.0).abs() < 1e-6, "{}", motion(portrait, "scale"));
    // covering the 9:16 frame, with its 10 % horizontal stretch kept
    let (sc, sw) = (motion(still, "scale"), motion(still, "scale_width"));
    assert!((sc / 100.0 - 1920.0 / 2000.0).abs() < 1e-6, "{sc}");
    assert!((sw / sc - 1.1).abs() < 1e-6, "{sw} / {sc}");
}

/// The first clip of `item` in the active sequence.
fn placed(s: &Session, item: ItemId) -> TrackItem {
    s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).find(|c| c.item == item).unwrap().clone()
}

/// Where `item`'s picture stands in the active sequence's frame at clip time `t`: left, top, right, bottom.
fn rect(s: &Session, item: ItemId, t: Tick) -> [f64; 4] {
    let (w, h) = s.project.source_size(item).unwrap();
    let m = filmcraft_render::motion_matrix(s.active_sequence().unwrap(), &placed(s, item), (w, h), s.project.source_par(item), t);
    let (a, b) = (m.apply(Vec2::ZERO), m.apply(Vec2::new(f64::from(w), f64::from(h))));
    [a.x, a.y, b.x, b.y]
}

/// A new 1920 × 1080 sequence with a `w` × `h` still on V1: orange, its left eighth white, so that
/// Auto Reframe finds its subject off centre.
fn still_in_a_wide_sequence(name: &str, w: u32, h: u32) -> (Session, ItemId) {
    let path = crate::media_test_util::tmp_dir(name).join("still.png");
    let pixel = |x, _| if x < w / 8 { image::Rgba([255, 255, 255, 255]) } else { image::Rgba([230, 120, 20, 255]) };
    image::RgbaImage::from_fn(w, h, pixel).save(&path).unwrap();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Wide", "width": 1920, "height": 1080})).unwrap();
    let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    s.execute("source.open", json!({"item": item.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    (s, item)
}

/// #2453 review: a picture-in-picture's size and its offset from the centre change by the same
/// factor. The offset used to follow the full-frame clips' zoom, which put a corner
/// picture-in-picture entirely outside a 9:16 frame.
#[test]
fn a_corner_picture_in_picture_stays_inside_the_new_frame() {
    // a landscape one in the top right quarter, and a portrait one at the right edge: that one
    // grows more than the frame's width does
    for (name, (w, h), scale, position) in [("landscape", (1920, 1080), 50.0, [1440.0, 270.0]), ("portrait", (1080, 1920), 28.125, [1920.0 - 151.875, 540.0])] {
        let (mut s, item) = still_in_a_wide_sequence(&format!("reframe-corner-{name}"), w, h);
        let clip = placed(&s, item).id.0;
        for (param, value) in [("scale", json!(scale)), ("position", json!(position))] {
            s.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": param, "value": value})).unwrap();
        }
        let old = rect(&s, item, Tick::ZERO);
        assert!(old[0] >= 960.0 - 1e-6 && old[2] <= 1920.0 + 1e-6, "{name}: right of the centre, inside the frame: {old:?}");
        s.execute("sequence.autoReframe", json!({"aspect": "9:16"})).unwrap();
        let new = rect(&s, item, Tick::ZERO);
        assert!(new[0] >= -1e-6 && new[1] >= -1e-6 && new[2] <= 1080.0 + 1e-6 && new[3] <= 1920.0 + 1e-6, "{name}: {old:?} → {new:?}");
        assert!(new[0] + new[2] > 1080.0, "{name}: still right of the centre: {new:?}");

        // the whole picture shows: no reframing window cuts into it
        let f = s.render_program(0.25).unwrap();
        let lit = f.px.as_chunks::<4>().0.iter().filter(|p| p[0] > 0.3).count() as f64;
        let area = (new[2] - new[0]) * (new[3] - new[1]) / 16.0;
        assert!((lit / area - 1.0).abs() < 0.05, "{name}: {lit} of {area} pixels show");
    }
}

/// A keyframed push-in from a corner picture-in-picture to the full frame: each Position keyframe
/// moves with the picture's size at its own time, so the clip starts inside the new frame and ends
/// covering it.
#[test]
fn a_keyframed_push_in_is_reframed_at_each_keyframe() {
    let (mut s, item) = still_in_a_wide_sequence("reframe-push-in", 1920, 1080);
    let clip = placed(&s, item).id;
    let end = Tick(filmcraft_time::TICKS_PER_SECOND);
    s.edit_sequence("push in", |q, _, _| {
        let motion = q.find_item_mut(clip).unwrap().1.effect_mut("motion").unwrap();
        for (param, from, to) in [
            ("scale", ParamValue::Float(50.0), ParamValue::Float(100.0)),
            ("position", ParamValue::Vec2(Vec2::new(1440.0, 270.0)), ParamValue::Vec2(Vec2::new(960.0, 540.0))),
        ] {
            let p = motion.param_mut(param).unwrap();
            p.toggle_animation(Tick::ZERO);
            p.set_at(Tick::ZERO, from);
            p.set_at(end, to);
        }
        Ok(())
    })
    .unwrap();
    s.execute("sequence.autoReframe", json!({"aspect": "9:16"})).unwrap();
    let (a, b) = (rect(&s, item, Tick::ZERO), rect(&s, item, end));
    assert!(a[0] >= 0.0 && a[1] >= 0.0 && a[2] <= 1080.0 && a[3] <= 1920.0, "starts inside: {a:?}");
    assert!(b[0] <= 1e-6 && b[1] <= 1e-6 && b[2] >= 1080.0 - 1e-6 && b[3] >= 1920.0 - 1e-6, "ends covering: {b:?}");
    assert!(placed(&s, item).effect("auto_reframe").is_some());
}

/// Set to Frame Size rounds the Scale to 0.1 %: a 2704 × 1520 clip it fitted (71.0 % for 71.005 %)
/// fills the frame, it is not a picture-in-picture.
#[test]
fn a_clip_fitted_with_a_rounded_scale_covers_the_new_frame() {
    let (mut s, item) = still_in_a_wide_sequence("reframe-rounded", 2704, 1520);
    let clip = placed(&s, item).id.0;
    s.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 71.0})).unwrap();
    s.execute("sequence.autoReframe", json!({"aspect": "9:16"})).unwrap();
    let r = rect(&s, item, Tick::ZERO);
    assert!(r[0] <= 1e-6 && r[1] <= 1e-6 && r[2] >= 1080.0 - 1e-6 && r[3] >= 1920.0 - 1e-6, "{r:?}");
}
