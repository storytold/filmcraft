use serde_json::json;

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;

fn demo() -> (Session, ClipId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let it = q.video_tracks[0].items[0].clone();
    // middle of the first V1 clip (past its fade from black)
    s.set_playhead(it.start + Tick(it.duration.0 / 2));
    s.state.selection = vec![it.id];
    (s, it.id)
}

fn px(img: &filmcraft_render::Image, fx: f32, fy: f32) -> [f32; 4] {
    img.get(((img.w as f32 * fx) as usize).min(img.w - 1), ((img.h as f32 * fy) as usize).min(img.h - 1))
}

fn dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max)
}

#[test]
fn masked_effect_applies_only_inside_the_mask() {
    let (mut s, clip) = demo();
    let plain = s.render_program(0.25).unwrap();
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    let inverted = s.render_program(0.25).unwrap();
    // ellipse mask on Invert, in the left half of the frame
    let r = s.execute("masks.add", json!({"effect": "invert", "shape": "ellipse", "center": [480, 540], "size": [600, 600]})).unwrap();
    assert_eq!(r["name"], "Mask (1)");
    assert_eq!(r["mask"], 0);
    let masked = s.render_program(0.25).unwrap();
    // inside: inverted; outside: untouched
    assert!(dist(px(&masked, 0.25, 0.5), px(&inverted, 0.25, 0.5)) < 1e-4);
    assert!(dist(px(&masked, 0.8, 0.5), px(&plain, 0.8, 0.5)) < 1e-4);
    assert!(dist(px(&plain, 0.25, 0.5), px(&inverted, 0.25, 0.5)) > 0.05, "invert changes the picture");
    // inverted mask swaps the regions
    s.execute("masks.set", json!({"clip": clip.0, "effect": "invert", "mask": 0, "inverted": true})).unwrap();
    let inv = s.render_program(0.25).unwrap();
    assert!(dist(px(&inv, 0.25, 0.5), px(&plain, 0.25, 0.5)) < 1e-4);
    assert!(dist(px(&inv, 0.8, 0.5), px(&inverted, 0.8, 0.5)) < 1e-4);
    // undo ×2 → no mask
    s.undo();
    s.undo();
    let back = s.render_program(0.25).unwrap();
    assert_eq!(back.px, inverted.px);
    assert!(s.state.selected_mask.is_none(), "selection follows undo");
}

#[test]
fn opacity_mask_cuts_out_the_clip() {
    let (mut s, clip) = demo();
    // V1 only: an opacity mask leaves black outside
    s.execute("masks.add", json!({"clip": clip.0, "shape": "polygon", "center": [960, 540], "size": [960, 540]})).unwrap();
    s.execute("masks.set", json!({"feather": 0})).unwrap();
    let img = s.render_program(0.25).unwrap();
    assert!(px(&img, 0.5, 0.5)[3] > 0.99, "inside opaque");
    let corner = px(&img, 0.05, 0.05);
    assert!(corner[0] + corner[1] + corner[2] < 1e-4, "outside cut: {corner:?}");
    let list = s.execute("masks.list", json!({})).unwrap();
    let m = &list["masks"][0];
    assert_eq!(m["effectId"], "opacity");
    assert_eq!(m["path"]["vertices"].as_array().unwrap().len(), 4);
    assert_eq!(m["selected"], true);
}

#[test]
fn keyframed_mask_path_interpolates() {
    let (mut s, clip) = demo();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    s.set_playhead(it.start);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "polygon", "center": [400, 400], "size": [200, 200]})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "opacity", "mask": 0, "param": "path"})).unwrap();
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    let t1 = it.start + rate.tick_of(10);
    s.set_playhead(t1);
    s.execute("masks.translate", json!({"delta": [100, -50]})).unwrap();
    // feather keyframes too, through the generic keyframe command
    s.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "opacity", "mask": 0, "param": "feather"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": "opacity", "mask": 0, "param": "feather", "value": 30.0})).unwrap();
    let mid = it.start + rate.tick_of(5);
    let l = s.execute("masks.list", json!({"time": mid.0})).unwrap();
    let v0 = &l["masks"][0]["path"]["vertices"][0]["p"];
    assert!((v0[0].as_f64().unwrap() - 350.0).abs() < 1e-6, "{v0}");
    assert!((v0[1].as_f64().unwrap() - 275.0).abs() < 1e-6, "{v0}");
    assert_eq!(l["masks"][0]["pathKeyframes"].as_array().unwrap().len(), 2);
    let end = s.execute("masks.list", json!({"time": t1.0})).unwrap();
    assert_eq!(end["masks"][0]["feather"], 30.0);
    // vertex edit at a keyframe replaces that keyframe; handles mirror unless broken
    s.execute("masks.moveVertex", json!({"vertex": 1, "handle": "out", "delta": [0, 40]})).unwrap();
    let e = s.execute("masks.list", json!({})).unwrap();
    let v1 = &e["masks"][0]["path"]["vertices"][1];
    assert_eq!(v1["out"], json!([0.0, 40.0]));
    assert_eq!(v1["in"], json!([-0.0, -40.0]));
    assert_eq!(e["masks"][0]["pathKeyframes"].as_array().unwrap().len(), 2);
    // add / remove vertices keep all keyframes interpolable
    s.execute("masks.addVertex", json!({"after": 0, "at": [500, 220]})).unwrap();
    let a = s.execute("masks.list", json!({"time": mid.0})).unwrap();
    assert_eq!(a["masks"][0]["path"]["vertices"].as_array().unwrap().len(), 5);
    s.execute("masks.removeVertex", json!({"vertex": 1})).unwrap();
    let a = s.execute("masks.list", json!({"time": mid.0})).unwrap();
    assert_eq!(a["masks"][0]["path"]["vertices"].as_array().unwrap().len(), 4);
}

#[test]
fn add_vertex_on_animated_path_clamps_oversized_index_and_rejects_empty_path() {
    let (mut s, clip) = demo();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    s.set_playhead(it.start);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "polygon", "center": [400, 400], "size": [200, 200]})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "opacity", "mask": 0, "param": "path"})).unwrap();
    s.set_playhead(it.start + rate.tick_of(10));
    s.execute("masks.translate", json!({"delta": [5, 0]})).unwrap();
    // an index past the last vertex appends instead of panicking
    s.execute("masks.addVertex", json!({"after": 100, "at": [1, 1]})).unwrap();
    let l = s.execute("masks.list", json!({})).unwrap();
    assert_eq!(l["masks"][0]["path"]["vertices"].as_array().unwrap().len(), 5);

    // an empty animated path is a parameter error and leaves the mask alone
    s.set_playhead(it.start);
    s.execute("masks.add", json!({"effect": "opacity", "path": {"vertices": [], "closed": false}})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "opacity", "mask": 1, "param": "path"})).unwrap();
    s.set_playhead(it.start + rate.tick_of(10));
    s.execute("masks.translate", json!({"mask": 1, "delta": [5, 0]})).unwrap();
    let e = s.execute("masks.addVertex", json!({"mask": 1, "after": 0, "at": [1, 1]})).unwrap_err().to_string();
    assert!(e.contains("no vertices"), "{e}");
    let l = s.execute("masks.list", json!({})).unwrap();
    assert_eq!(l["masks"][1]["path"]["vertices"].as_array().unwrap().len(), 0);

    // a static empty path still takes its first vertex
    s.execute("masks.add", json!({"effect": "opacity", "path": {"vertices": [], "closed": false}})).unwrap();
    s.execute("masks.addVertex", json!({"mask": 2, "after": 0, "at": [1, 1]})).unwrap();
    let l = s.execute("masks.list", json!({})).unwrap();
    assert_eq!(l["masks"][2]["path"]["vertices"].as_array().unwrap().len(), 1);
}

#[test]
fn merged_drag_is_one_undo_step_and_project_round_trips() {
    let (mut s, _) = demo();
    s.execute("effects.apply", json!({"effect": "gaussian_blur"})).unwrap();
    s.execute("masks.add", json!({"effect": "gaussian_blur", "shape": "ellipse"})).unwrap();
    let n = s.history.undo.len();
    for _ in 0..5 {
        s.execute("masks.translate", json!({"delta": [3, 1], "merge": "drag-1"})).unwrap();
    }
    assert_eq!(s.history.undo.len(), n + 1);
    let after_first = s.execute("masks.list", json!({})).unwrap()["masks"][0]["path"].clone();
    for begin in [true, false] {
        s.execute("masks.translate", json!({"delta": [3, 1], "merge": "drag-1", "begin": begin})).unwrap();
    }
    assert_eq!(s.history.undo.len(), n + 2, "a new drag starts a separate undo step");
    s.undo();
    assert_eq!(s.execute("masks.list", json!({})).unwrap()["masks"][0]["path"], after_first);
    s.execute("masks.set", json!({"mode": "subtract", "trackMethod": "position", "expansion": -4})).unwrap();
    let bytes = filmcraft_format::encode(&s.project, false);
    let back = filmcraft_format::decode(&bytes).unwrap().project;
    assert_eq!(&back, &*s.project);
    let l = s.execute("masks.list", json!({})).unwrap();
    assert_eq!(l["masks"][0]["mode"], "Subtract");
    assert_eq!(l["masks"][0]["trackMethod"], "Position");
    assert!(s.execute("masks.add", json!({"effect": "motion"})).is_err(), "Motion has no masks");
}

// ---------------------------------------------------------------- tracking

/// A 320×240 24 fps clip of a textured disc moving under a known similarity motion over a static
/// textured background.
struct Moving {
    info: filmcraft_media::MediaInfo,
}

fn texture(u: f64, v: f64) -> f64 {
    let s = (u * 0.21).sin() * (v * 0.17).cos() + 0.5 * ((u + v) * 0.43).sin() + 0.35 * ((u * 0.9 - v * 0.6).sin() * (v * 0.75).cos());
    let (iu, iv) = ((u / 6.0).floor() as i64, (v / 6.0).floor() as i64);
    let mut x = (iu.wrapping_mul(73_856_093) ^ iv.wrapping_mul(19_349_663)) as u64;
    x ^= x >> 13;
    x = x.wrapping_mul(0x5bd1_e995);
    let h = (x >> 40) as f64 / (1u64 << 24) as f64;
    (0.5 + 0.22 * s + 0.12 * h).clamp(0.0, 1.0)
}

/// Ground-truth pose of the disc at frame `k`: translation, 1.5°/frame rotation, +1 %/frame scale.
fn truth(k: f64) -> filmcraft_geom::Affine {
    filmcraft_geom::Affine::motion(
        filmcraft_geom::Vec2::new(120.0 + 3.0 * k, 110.0 + 1.2 * k),
        filmcraft_geom::Vec2::new(1.0 + 0.01 * k, 1.0 + 0.01 * k),
        1.5 * k,
        filmcraft_geom::Vec2::ZERO,
    )
}

impl filmcraft_media::MediaSource for Moving {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
        let rate = filmcraft_time::FrameRate::FPS_24;
        let k = rate.frame_at(req.time) as f64;
        let inv = truth(k).inverse().unwrap();
        let (w, h) = (320usize, 240usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let mut acc = 0.0;
                for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let p = filmcraft_geom::Vec2::new(x as f64 + ox, y as f64 + oy);
                    let o = inv.apply(p);
                    acc += if o.length() < 70.0 { texture(o.x + 200.0, o.y + 300.0) } else { 0.25 + 0.1 * texture(p.x * 0.5 + 900.0, p.y * 0.5) };
                }
                let v = (acc / 4.0 * 255.0).round() as u8;
                px[(y * w + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        Ok(std::sync::Arc::new(filmcraft_frame::VideoFrame::rgba8(w as u32, h as u32, px)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

fn tracking_session() -> (Session, ClipId) {
    use filmcraft_media::MediaSource;
    let rate = filmcraft_time::FrameRate::FPS_24;
    let g = filmcraft_media::generators::GeneratorSource::new(
        filmcraft_media::Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] },
        320,
        240,
        rate,
        rate.tick_of(48),
    );
    let info = g.info().clone();
    let mut p = filmcraft_project::Project::new("track");
    let item = p.add_item(
        "moving",
        filmcraft_project::Label::Iris,
        filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::Generator(g.generator.clone()),
            info: info.clone(),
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
    );
    let seq = p.new_sequence("s", filmcraft_project::SequenceSettings { width: 320, height: 240, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let ti =
        p.make_track_item(item, filmcraft_project::TrackKind::Video, Tick::ZERO, filmcraft_time::TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate).unwrap();
    let clip = ti.id;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    let mut s = Session { project: std::sync::Arc::new(p), ..Default::default() };
    s.state.active_sequence = Some(seq);
    s.state.selection = vec![clip];
    s.media.insert(item, std::sync::Arc::new(Moving { info }));
    (s, clip)
}

#[test]
fn tracking_follows_known_motion_forward_and_backward() {
    let (mut s, _) = tracking_session();
    let rate = filmcraft_time::FrameRate::FPS_24;
    s.set_playhead(rate.tick_of(10));
    // a circle of radius 45 inside the disc at frame 10
    let c = truth(10.0).apply(filmcraft_geom::Vec2::ZERO);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
    let path0 = s.execute("masks.list", json!({})).unwrap()["masks"][0]["path"].clone();
    let p0 = crate::masks::path_from_json(&path0).unwrap();
    // object coordinates of the mask vertices (they ride on the disc)
    let inv10 = truth(10.0).inverse().unwrap();
    let obj: Vec<filmcraft_geom::Vec2> = p0.vertices.iter().map(|v| inv10.apply(v.p)).collect();
    let r = s.execute("masks.track", json!({"direction": "forward", "frames": 12, "wait": true})).unwrap();
    assert_eq!(r["frames"], 12, "{r}");
    assert!(s.mask_jobs.is_empty());
    let r = s.execute("masks.track", json!({"direction": "backward", "frames": 8, "wait": true, "method": "positionScaleRotation"})).unwrap();
    assert_eq!(r["frames"], 8);
    let l = s.execute("masks.list", json!({})).unwrap();
    let keys: Vec<i64> = l["masks"][0]["pathKeyframes"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert_eq!(keys.len(), 21, "frames 2..=22: {keys:?}");
    let mut worst = 0.0f64;
    for f in [2i64, 6, 10, 14, 18, 22] {
        let t = rate.tick_of(f);
        let m = s.execute("masks.list", json!({"time": t.0})).unwrap();
        let path = crate::masks::path_from_json(&m["masks"][0]["path"]).unwrap();
        for (v, o) in path.vertices.iter().zip(&obj) {
            worst = worst.max((v.p - truth(f as f64).apply(*o)).length());
        }
    }
    eprintln!("mask tracking: max vertex error {worst:.3} px over -8..+12 frames");
    assert!(worst < 1.5, "max vertex error {worst} px");
    // the two tracking runs are two undo steps
    let h = s.execute("history.list", json!({})).unwrap();
    let undo: Vec<&str> = h["undo"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(&undo[undo.len() - 2..], ["Track Mask", "Track Mask"], "{undo:?}");
}

#[test]
fn tracking_runs_in_the_background_and_can_be_cancelled() {
    let (mut s, _) = tracking_session();
    let c = truth(0.0).apply(filmcraft_geom::Vec2::ZERO);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
    let r = s.execute("masks.track", json!({"direction": "forward"})).unwrap();
    let job = r["job"].as_u64().unwrap();
    assert_eq!(r["frames"], 47);
    assert!(s.execute("masks.track", json!({})).is_err(), "one job per mask");
    s.execute("jobs.cancel", json!({"job": job})).unwrap();
    let t0 = std::time::Instant::now();
    while !s.mask_jobs.is_empty() && t0.elapsed().as_secs() < 60 {
        s.poll_persistence();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.mask_jobs.is_empty());
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    let j = jobs.as_array().unwrap().iter().find(|j| j["id"] == job).unwrap().clone();
    assert_eq!(j["finished"], true);
    let n = s.execute("masks.list", json!({})).unwrap()["masks"][0]["pathKeyframes"].as_array().unwrap().len();
    assert!(n < 48, "stopped early ({n} keyframes)");
    assert!(s.execute("masks.track", json!({"direction": "backward"})).is_err(), "nothing before the first frame");
}

/// A job that writes no stream (mask tracking) has no encoder to name: the result says so by
/// leaving the field out (#4339).
#[test]
fn a_non_stream_report_has_no_encoder() {
    let (mut s, _) = tracking_session();
    let rate = filmcraft_time::FrameRate::FPS_24;
    s.set_playhead(rate.tick_of(10));
    // a circle of radius 45 inside the disc at frame 10
    let c = truth(10.0).apply(filmcraft_geom::Vec2::ZERO);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
    let r = s.execute("masks.track", json!({"direction": "forward", "frames": 2, "wait": true})).unwrap();
    let result = &r["status"]["result"];
    assert!(result.is_object(), "the job reports its result: {r}");
    assert!(result.get("encoder").is_none(), "a report with no stream names no encoder: {result}");
    assert!(result.get("encoder_id").is_none(), "{result}");
    assert!(result.get("declined").is_none(), "{result}");
    // and the report itself keeps the empty name
    let id = r["job"].as_u64().unwrap();
    let job = s.jobs.iter().find(|j| j.id == id).unwrap();
    let res = job.result.lock().unwrap_or_else(|e| e.into_inner());
    let report = res.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(report.encoder, None, "a job that writes no stream names no encoder");
    assert_eq!(report.encoder_id, "");
    assert!(report.warnings.is_empty(), "and has nothing to warn about");
}

/// #813: a rectangle mask with rounded corners (created rounded, or rounded afterwards) cuts the
/// clip's corners away while the edges stay where they were; one undo step, every keyframe.
#[test]
fn rounded_rectangle_masks_cut_their_corners() {
    let (mut s, clip) = demo();
    // a 960×540 opacity mask in the middle of the 1920×1080 frame, rounded by 200 px
    s.execute("masks.add", json!({"clip": clip.0, "shape": "rectangle", "center": [960, 540], "size": [960, 540], "cornerRadius": 200})).unwrap();
    s.execute("masks.set", json!({"feather": 0})).unwrap();
    let list = s.execute("masks.list", json!({})).unwrap();
    assert_eq!(list["masks"][0]["path"]["vertices"].as_array().unwrap().len(), 8);
    let img = s.render_program(0.25).unwrap();
    // just inside the rectangle's corner: cut away; middle of an edge and the centre: kept
    let corner = px(&img, 0.26, 0.26);
    assert!(corner[0] + corner[1] + corner[2] < 1e-4, "rounded corner cut: {corner:?}");
    assert!(px(&img, 0.5, 0.26)[3] > 0.99, "top edge kept");
    assert!(px(&img, 0.5, 0.5)[3] > 0.99, "inside kept");

    // round an existing 4-point mask: same picture, one undo step back to sharp corners
    s.undo();
    s.undo();
    s.execute("masks.add", json!({"clip": clip.0, "shape": "polygon", "center": [960, 540], "size": [960, 540]})).unwrap();
    s.execute("masks.set", json!({"feather": 0})).unwrap();
    let sharp = s.render_program(0.25).unwrap();
    assert!(px(&sharp, 0.26, 0.26)[3] > 0.99, "a sharp corner keeps the clip");
    let r = s.execute("masks.roundCorners", json!({"radius": 200})).unwrap();
    assert_eq!(r["corners"], 4);
    assert_eq!(s.render_program(0.25).unwrap().px, img.px, "rounding afterwards = creating rounded");
    // nothing left to round; bad radii are refused without changing the mask
    assert!(s.execute("masks.roundCorners", json!({"radius": 50})).is_err());
    for radius in [json!(0), json!(-5), json!("big"), json!(null)] {
        assert!(s.execute("masks.roundCorners", json!({"radius": radius})).is_err(), "{radius}");
    }
    s.undo();
    assert_eq!(s.render_program(0.25).unwrap().px, sharp.px, "one undo step restores the sharp corners");
}

#[test]
fn rounding_an_animated_mask_rounds_every_keyframe_and_only_the_chosen_corners() {
    let (mut s, clip) = demo();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    s.set_playhead(it.start);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "polygon", "center": [400, 400], "size": [200, 200]})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "opacity", "mask": 0, "param": "path"})).unwrap();
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    s.set_playhead(it.start + rate.tick_of(10));
    s.execute("masks.translate", json!({"delta": [300, 0]})).unwrap();
    // only vertices 0 and 2 (top-left, bottom-right), out-of-range indices ignored
    let r = s.execute("masks.roundCorners", json!({"radius": 30, "vertices": [0, 2, 99]})).unwrap();
    assert_eq!(r["corners"], 2);
    let m = &s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().find(|e| e.effect == "opacity").unwrap().masks[0];
    assert_eq!(m.path.keyframes.len(), 2);
    for k in &m.path.keyframes {
        let filmcraft_project::ParamValue::Path(p) = &k.value else { panic!("path keyframe") };
        assert_eq!(p.len(), 6, "both keyframes rounded the same corners");
        assert_eq!(p.vertices.iter().filter(|v| v.is_corner()).count(), 2, "vertices 1 and 3 stay sharp");
    }
    // halfway the path still interpolates (equal vertex counts)
    let l = s.execute("masks.list", json!({"time": (it.start + rate.tick_of(5)).0})).unwrap();
    let v = l["masks"][0]["path"]["vertices"].as_array().unwrap();
    assert_eq!(v.len(), 6);
    assert!((v[0]["p"][0].as_f64().unwrap() - 450.0).abs() < 1e-6, "{}", v[0]);
}

/// `path_to_json` → `path_from_json` keeps the Bézier tangents (they used to come back as zero, so
/// a pen mask's dragged-out curves were committed as corners; #853).
#[test]
fn path_json_round_trip_keeps_tangents() {
    use filmcraft_geom::Vec2;
    use filmcraft_project::mask::{MaskPath, MaskVertex};
    let path = MaskPath {
        vertices: vec![
            MaskVertex { p: Vec2::new(10.0, 20.0), t_in: Vec2::new(-5.0, 0.0), t_out: Vec2::new(5.0, 0.0) },
            MaskVertex::corner(Vec2::new(80.0, 20.0)),
            MaskVertex { p: Vec2::new(40.0, 90.0), t_in: Vec2::new(3.0, -4.0), t_out: Vec2::new(-3.0, 4.0) },
        ],
        closed: true,
    };
    assert_eq!(crate::masks::path_from_json(&crate::masks::path_to_json(&path)), Some(path.clone()));
    // the serialized project form still parses
    assert_eq!(crate::masks::path_from_json(&serde_json::to_value(&path).unwrap()), Some(path));
}

/// `masks.moveVertex` with `vertices` moves several points by the same delta in one edit (the
/// Program monitor's multi-vertex drag, #3150); a bad index leaves every vertex where it was.
#[test]
fn move_vertex_moves_a_list_of_vertices_together() {
    let (mut s, _) = demo();
    s.execute("masks.add", json!({"effect": "opacity", "shape": "polygon", "center": [400, 400], "size": [200, 200]})).unwrap();
    let pts = |s: &mut Session| -> Vec<(f64, f64)> {
        let l = s.execute("masks.list", json!({})).unwrap();
        l["masks"][0]["path"]["vertices"].as_array().unwrap().iter().map(|v| (v["p"][0].as_f64().unwrap(), v["p"][1].as_f64().unwrap())).collect()
    };
    let before = pts(&mut s);
    let n = s.history.undo.len();
    // two frames of one drag, a vertex listed twice moves once
    for _ in 0..2 {
        s.execute("masks.moveVertex", json!({"vertices": [0, 2, 2], "delta": [10, -5], "merge": "vertex-1"})).unwrap();
    }
    assert_eq!(s.history.undo.len(), n + 1, "one undo step for the drag");
    let after = pts(&mut s);
    for i in [0, 2] {
        assert_eq!(after[i], (before[i].0 + 20.0, before[i].1 - 10.0), "vertex {i}");
    }
    for i in [1, 3] {
        assert_eq!(after[i], before[i], "vertex {i} stays");
    }
    // an index past the last vertex moves nothing
    let e = s.execute("masks.moveVertex", json!({"vertices": [1, 9], "delta": [10, 0]})).unwrap_err().to_string();
    assert!(e.contains("no vertex 9"), "{e}");
    assert_eq!(pts(&mut s), after);
    // a list moves points, by a delta
    assert!(s.execute("masks.moveVertex", json!({"vertices": [1], "to": [0, 0]})).is_err());
    assert!(s.execute("masks.moveVertex", json!({"vertices": [1], "handle": "in", "delta": [1, 0]})).is_err());
    assert!(s.execute("masks.moveVertex", json!({"vertices": "1", "delta": [1, 0]})).is_err());
    s.undo();
    assert_eq!(pts(&mut s), before);
}

#[test]
fn background_tracking_is_applied_without_a_ui_frame_loop() {
    // headless sessions (CLI, MCP) never call `poll_persistence`: commands alone must apply the job (#3302)
    let (mut s, _) = tracking_session();
    let c = truth(0.0).apply(filmcraft_geom::Vec2::ZERO);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
    let r = s.execute("masks.track", json!({"direction": "forward", "frames": 6})).unwrap();
    let job = r["job"].clone();
    let t0 = std::time::Instant::now();
    loop {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        let done = jobs.as_array().unwrap().iter().any(|j| j["id"] == job && j["finished"] == true);
        if done || t0.elapsed().as_secs() > 60 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let l = s.execute("masks.list", json!({})).unwrap();
    let keys = l["masks"][0]["pathKeyframes"].as_array().unwrap().len();
    assert_eq!(keys, 7, "{l}");
    assert!(s.mask_jobs.is_empty());
    s.execute("masks.track", json!({"direction": "forward", "frames": 2, "wait": true})).unwrap();
}

#[test]
fn replacing_the_project_drops_pending_tracking_jobs() {
    // a job started on the old project must not write into the new one
    let (mut s, _) = tracking_session();
    let c = truth(0.0).apply(filmcraft_geom::Vec2::ZERO);
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
    let job = s.execute("masks.track", json!({"direction": "forward"})).unwrap()["job"].clone();
    assert_eq!(s.mask_jobs.len(), 1);
    s.execute("file.newProject", json!({"name": "Fresh", "force": true})).unwrap();
    assert!(s.mask_jobs.is_empty(), "stale job survived file.newProject");
    for _ in 0..20 {
        s.poll_persistence();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.mask_jobs.is_empty());
    let h = s.execute("history.list", json!({})).unwrap();
    assert!(!h["undo"].as_array().unwrap().iter().any(|v| v == "Track Mask"), "{h}");
    // the new project has no masks and no Mask Path keyframes
    if let Ok(l) = s.execute("masks.list", json!({})) {
        assert!(l["masks"].as_array().is_none_or(|m| m.is_empty()), "{l}");
    }
    let project = serde_json::to_string(&*s.project).unwrap().to_lowercase();
    assert!(!project.contains("mask"), "stale mask data in new project");
    // the discarded job was told to stop (the worker may not have noticed yet on a slow machine,
    // so its `finished` flag is not waited for)
    let j = s.jobs.iter().find(|j| json!(j.id) == job).expect("the tracking job is listed");
    assert!(j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed), "{}", j.to_json());
}

#[test]
fn every_project_replacing_path_drops_pending_tracking_jobs() {
    // the epoch check covers paths that never call `discard_jobs`: recover (`install_project`), demo, close, template
    let tpl = std::env::temp_dir().join(format!("filmcraft-mask-epoch-{}.fcproj", std::process::id())).to_string_lossy().to_string();
    for path in ["recover", "demo", "close", "template"] {
        let (mut s, _) = tracking_session();
        s.execute("file.saveAsTemplate", json!({"path": tpl})).unwrap();
        let c = truth(0.0).apply(filmcraft_geom::Vec2::ZERO);
        s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse", "center": [c.x, c.y], "size": [90, 90]})).unwrap();
        s.execute("masks.track", json!({"direction": "forward"})).unwrap();
        assert_eq!(s.mask_jobs.len(), 1);
        match path {
            "recover" => crate::commands::install_project(&mut s, filmcraft_project::Project::new("Recovered"), None, false),
            "demo" => drop(s.execute("file.openDemoProject", json!({"force": true})).unwrap()),
            "close" => drop(s.execute("file.closeProject", json!({"force": true})).unwrap()),
            _ => drop(s.execute("file.newProjectFromTemplate", json!({"template": tpl, "force": true})).unwrap()),
        }
        for _ in 0..20 {
            s.poll_persistence();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(s.mask_jobs.is_empty(), "stale job survived {path}");
        let h = s.execute("history.list", json!({})).unwrap();
        assert!(!h["undo"].as_array().unwrap().iter().any(|v| v == "Track Mask"), "{path}: {h}");
        let project = serde_json::to_string(&*s.project).unwrap();
        assert!(!project.contains("pathKeyframes") && !project.to_lowercase().contains("\"masks\":[{"), "{path}: stale mask data");
    }
    let _ = std::fs::remove_file(&tpl);
}

/// A new mask is drawn in the clip's picture: a clip of a subclip of a subclip draws it in its
/// media's picture, as a clip of the movie does, not in the sequence's frame.
#[test]
fn a_subclip_of_a_subclip_draws_a_new_mask_in_its_media_picture() {
    let (mut s, media, direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    // a sequence of another size than the media, so a mask drawn in the sequence's frame shows
    s.execute("file.newSequence", json!({"fps": 25, "width": 640, "height": 360})).unwrap();
    assert_ne!(s.project.source_size(media), Some((640, 360)));
    let rate = s.project.item_rate(media);
    let mask = |s: &mut Session, item: filmcraft_project::ItemId, track: &str| {
        let p = json!({"item": item.0, "track": track, "audio": false, "time": 0, "sourceIn": rate.tick_of(30).0, "duration": rate.tick_of(20).0});
        let clip = ClipId(s.execute("timeline.place", p).unwrap()["clips"][0].as_u64().unwrap());
        let r = s.execute("masks.add", json!({"clip": clip.0})).unwrap();
        let (_, it) = s.active_sequence().unwrap().find_item(clip).unwrap();
        it.effects[r["effect"].as_u64().unwrap() as usize].masks[r["mask"].as_u64().unwrap() as usize].path.clone()
    };
    let movie = mask(&mut s, media, "V1");
    for (item, track) in [(direct, "V2"), (nested, "V3")] {
        assert_eq!(mask(&mut s, item, track), movie, "{item:?}");
    }
}

#[test]
fn splitting_an_animated_closing_curve_preserves_the_path_between_keys_and_undo() {
    let (mut s, clip) = demo();
    let seq = s.active_sequence().unwrap();
    let start = seq.find_item(clip).unwrap().1.start;
    let frame = seq.settings.frame_rate;
    let times = [start, start + frame.tick_of(5), start + frame.tick_of(10)];
    s.set_playhead(start);
    s.execute("masks.add", json!({"shape":"ellipse", "center":[400,300], "size":[300,200]})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip":clip.0, "effect":"opacity", "mask":0, "param":"path"})).unwrap();
    s.set_playhead(times[2]);
    s.execute("masks.moveVertex", json!({"vertex":0,"delta":[50,30]})).unwrap();
    s.set_playhead(times[1]);
    let paths = |s: &mut Session| {
        times.map(|time| {
            let list = s.execute("masks.list", json!({"time":time.0})).unwrap();
            let m = &list["masks"][0];
            assert_eq!(m["pathKeyframes"].as_array().unwrap().len(), 2);
            crate::masks::path_from_json(&m["path"]).unwrap()
        })
    };
    let before = paths(&mut s);
    s.execute("masks.addVertex", json!({"after":3,"split":0.25})).unwrap();
    for (old, new) in before.iter().zip(paths(&mut s)) {
        let (a, b) = (old.segments(), new.segments());
        assert_eq!(b.len(), 5);
        assert_eq!(a[..3], b[..3]);
        let eval = |[p, q, r, s]: [filmcraft_geom::Vec2; 4], t| filmcraft_project::mask::cubic(p, q, r, s, t);
        for i in 0..=100 {
            let t = f64::from(i) / 100.0;
            let actual = if t <= 0.25 { eval(b[3], t / 0.25) } else { eval(b[4], (t - 0.25) / 0.75) };
            assert!((actual - eval(a[3], t)).length() < 1e-8);
        }
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(paths(&mut s), before);
}

fn effect_masks(s: &Session, clip: ClipId, effect: &str) -> Vec<filmcraft_project::Mask> {
    let (_, it) = s.active_sequence().unwrap().find_item(clip).unwrap();
    it.effects.iter().find(|e| e.effect.as_str() == effect).unwrap().masks.clone()
}

/// Copy one mask and paste it back onto the same effect, then onto another clip's effect (#6412):
/// the pasted mask carries the copied settings, editing it leaves the original alone, and undo
/// removes only the pasted mask.
#[test]
fn copy_and_paste_a_mask_within_and_between_clips() {
    let (mut s, clip_a) = demo();
    let clip_b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"effect": "invert", "shape": "ellipse", "center": [480, 540], "size": [600, 600]})).unwrap();
    s.execute("masks.set", json!({"feather": 25})).unwrap();
    let original = effect_masks(&s, clip_a, "invert")[0].clone();
    assert_eq!(s.execute("masks.copy", json!({})).unwrap()["copied"], 1);
    let r = s.execute("masks.paste", json!({"clip": clip_a.0, "effect": "invert"})).unwrap();
    assert_eq!(r["mask"], 1);
    assert_eq!(s.state.selected_mask.map(|m| m.mask), Some(1), "the pasted mask is selected");
    let masks = effect_masks(&s, clip_a, "invert");
    assert_eq!(masks.len(), 2);
    assert_eq!(masks[1], original);
    // Editing the copy leaves the original alone.
    s.execute("masks.set", json!({"clip": clip_a.0, "effect": "invert", "mask": 1, "feather": 40})).unwrap();
    let masks = effect_masks(&s, clip_a, "invert");
    assert_eq!(masks[0], original);
    assert_ne!(masks[1].feather, original.feather);
    // Paste onto another clip's same effect: still the copied settings, not the edited copy.
    s.state.selection = vec![clip_b];
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.paste", json!({"clip": clip_b.0, "effect": "invert"})).unwrap();
    assert_eq!(effect_masks(&s, clip_b, "invert"), vec![original]);
    // Undo removes only the pasted mask.
    s.undo();
    assert!(effect_masks(&s, clip_b, "invert").is_empty());
    assert_eq!(effect_masks(&s, clip_a, "invert").len(), 2);
}

/// With a mask selected, Edit ▸ Copy / Paste act on the mask, not the timeline clip (#6412) —
/// and Copy stays enabled when the mask is the only selection.
#[test]
fn edit_copy_and_paste_prefer_the_selected_mask() {
    let (mut s, clip) = demo();
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"clip": clip.0, "effect": "invert", "shape": "ellipse"})).unwrap();
    assert!(s.state.selected_mask.is_some());
    let items_before = s.active_sequence().unwrap().video_tracks[0].items.len();
    assert_eq!(s.execute("edit.copy", json!({})).unwrap()["copied"], 1);
    assert!(s.state.clipboard.is_empty(), "mask copy must not copy the clip");
    assert!(s.state.mask_clipboard.is_some());
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(effect_masks(&s, clip, "invert").len(), 2, "Paste lands the mask on its effect");
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), items_before, "no clip was pasted");
    // Mask-only selection still enables Copy.
    s.execute("masks.select", json!({"clip": clip.0, "effect": "invert", "mask": 0})).unwrap();
    s.state.selection.clear();
    assert!(s.is_enabled("edit.copy"), "mask-only selection enables Copy");
    assert_eq!(s.execute("edit.copy", json!({})).unwrap()["copied"], 1);
}

/// Paste with no destination addressed lands on the selected effect (#6412), and Paste Mask is
/// disabled while the mask clipboard is empty.
#[test]
fn paste_uses_the_selected_effect_as_destination() {
    let (mut s, clip) = demo();
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"effect": "invert", "shape": "ellipse"})).unwrap();
    assert!(!s.is_enabled("masks.paste"), "nothing to paste yet");
    s.execute("masks.copy", json!({})).unwrap();
    assert!(s.is_enabled("masks.paste"));
    s.execute("effects.select", json!({"clip": clip.0, "effect": "invert"})).unwrap();
    assert!(s.state.selected_mask.is_none());
    let r = s.execute("masks.paste", json!({})).unwrap();
    assert_eq!(r["clip"], clip.0);
    assert_eq!(effect_masks(&s, clip, "invert").len(), 2);
}

/// One clipboard (#6412): copying clips or captions after copying a mask replaces the mask
/// clipboard, so Paste (and Paste Insert) place the newer copy, not the older mask.
#[test]
fn copying_clips_or_captions_after_a_mask_clears_the_mask_clipboard() {
    let (mut s, clip_a) = demo();
    let clip_b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"clip": clip_a.0, "effect": "invert", "shape": "ellipse"})).unwrap();
    s.execute("masks.copy", json!({})).unwrap();
    assert!(s.state.mask_clipboard.is_some());

    // Copying another clip replaces the mask clipboard.
    s.state.selection = vec![clip_b];
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.mask_clipboard.is_none(), "clip copy clears the mask clipboard");
    assert!(!s.state.clipboard.is_empty());
    let items_before = s.active_sequence().unwrap().video_tracks[0].items.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), items_before + 1, "Paste lands the copied clip, not the mask");
    assert_eq!(effect_masks(&s, clip_a, "invert").len(), 1, "no mask was pasted");

    // Copying captions replaces it too.
    s.execute("masks.select", json!({"clip": clip_a.0, "effect": "invert", "mask": 0})).unwrap();
    s.execute("masks.copy", json!({})).unwrap();
    assert!(s.state.mask_clipboard.is_some());
    s.execute("captions.add", json!({"text": "Hello"})).unwrap();
    assert!(!s.state.caption_selection.is_empty(), "the new caption is selected");
    let r = s.execute("edit.copy", json!({})).unwrap();
    assert!(r["copied"].as_u64().is_some_and(|n| n > 0), "captions were copied");
    assert!(s.state.mask_clipboard.is_none(), "caption copy clears the mask clipboard");
    assert!(!s.state.caption_clipboard.is_empty());
}

/// A retained mask whose clip is no longer selected is not the Copy target (#6412): selecting
/// clip B keeps A's mask selection for later, but Edit ▸ Copy copies B. A stale mask that no
/// longer resolves in the active sequence never blocks a valid copy either.
#[test]
fn retained_mask_does_not_override_the_selected_clip_on_copy() {
    let (mut s, clip_a) = demo();
    let clip_b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"clip": clip_a.0, "effect": "invert", "shape": "ellipse"})).unwrap();
    assert!(s.state.selected_mask.is_some_and(|m| m.clip == clip_a));
    s.execute("timeline.select", json!({"clips": [clip_b.0]})).unwrap();
    assert!(s.state.selected_mask.is_some_and(|m| m.clip == clip_a), "the mask selection is retained");
    assert!(s.is_enabled("edit.copy"));
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.clipboard.iter().any(|(_, _, c)| c.id == clip_b), "Copy copies the selected clip B, not A's hidden mask");
    assert!(s.state.mask_clipboard.is_none());

    // A stale mask from another sequence (unresolvable here) does not block the copy.
    s.state.selected_mask = Some(crate::masks::MaskSel { clip: ClipId(999_999), effect: 0, mask: 0 });
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.clipboard.iter().any(|(_, _, c)| c.id == clip_b));
    assert!(s.state.mask_clipboard.is_none());
}

/// Paste lands on the selected effect's clip even when the timeline selection is elsewhere
/// (or empty): Effect Controls is showing that effect, so it is the paste destination.
#[test]
fn paste_uses_the_selected_effect_clip_when_the_timeline_selection_is_elsewhere() {
    let (mut s, clip_a) = demo();
    let clip_b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"clip": clip_a.0, "effect": "invert", "shape": "ellipse"})).unwrap();
    s.execute("masks.copy", json!({})).unwrap();
    s.state.selection = vec![clip_b];
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("effects.select", json!({"clip": clip_b.0, "effect": "invert"})).unwrap();
    assert!(s.state.selected_mask.is_none());
    assert!(s.state.selected_effect.as_ref().is_some_and(|e| e.clip == clip_b));
    // The timeline goes back to A: B's selected effect is still the destination, not the
    // timeline selection.
    s.state.selection = vec![clip_a];
    let r = s.execute("masks.paste", json!({})).unwrap();
    assert_eq!(r["clip"], clip_b.0, "Paste lands on the selected effect's clip, not the timeline selection");
    // With the timeline selection empty, the selected effect is the only destination.
    s.state.selection.clear();
    let r = s.execute("masks.paste", json!({})).unwrap();
    assert_eq!(r["clip"], clip_b.0, "Paste lands on the selected effect's clip");
    assert_eq!(effect_masks(&s, clip_b, "invert").len(), 2);
    assert_eq!(effect_masks(&s, clip_a, "invert").len(), 1, "A is unchanged");
}

/// A retained mask whose clip is no longer selected does not decide the Paste
/// destination either: Paste falls through to the selected clip, as Copy does.
#[test]
fn retained_mask_does_not_override_the_selected_clip_on_paste() {
    let (mut s, clip_a) = demo();
    let clip_b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"clip": clip_a.0, "effect": "invert", "shape": "ellipse"})).unwrap();
    s.execute("masks.copy", json!({})).unwrap();
    // B gets the same effect, then becomes the timeline selection; A's mask
    // selection is retained and no effect is selected.
    s.state.selection = vec![clip_b];
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.state.selected_effect = None;
    s.state.selection = vec![clip_b];
    assert!(s.state.selected_mask.is_some_and(|m| m.clip == clip_a), "the mask selection is retained");
    let r = s.execute("masks.paste", json!({"effect": "invert"})).unwrap();
    assert_eq!(r["clip"], clip_b.0, "Paste lands on the selected clip B, not retained A's mask clip");
    assert_eq!(effect_masks(&s, clip_b, "invert").len(), 1);
    assert_eq!(effect_masks(&s, clip_a, "invert").len(), 1, "A is unchanged");
}

/// Malformed explicit selectors are rejected instead of falling back to the
/// selection (as `masks.remove` already does): `{"mask": "bad"}` must not copy
/// the selected mask, and `{"effect": false}` must not paste onto Opacity.
#[test]
fn malformed_copy_and_paste_selectors_are_rejected() {
    let (mut s, clip) = demo();
    s.execute("effects.apply", json!({"effect": "invert"})).unwrap();
    s.execute("masks.add", json!({"effect": "invert", "shape": "ellipse"})).unwrap();
    for p in [json!({"mask": "bad"}), json!({"clip": "bad"}), json!({"effect": false})] {
        assert!(s.execute("masks.copy", p.clone()).is_err(), "copy rejects {p}");
        assert!(s.state.mask_clipboard.is_none(), "a rejected copy leaves the clipboard empty");
    }
    s.execute("masks.copy", json!({})).unwrap();
    for p in [json!({"effect": false}), json!({"clip": "bad"})] {
        assert!(s.execute("masks.paste", p.clone()).is_err(), "paste rejects {p}");
    }
    assert_eq!(effect_masks(&s, clip, "invert").len(), 1, "a rejected paste adds no mask");
}
