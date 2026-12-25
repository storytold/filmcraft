use serde_json::json;

use crate::{Services, Session};
use filmcraft_color::{Lut, Lut3d};
use filmcraft_project::{ClipId, ParamValue};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// The first V1 clip under the playhead, selected.
fn pick_clip(s: &mut Session) -> ClipId {
    let q = s.active_sequence().unwrap();
    let t = s.playhead();
    // the demo opens with the playhead inside the first V1 clip (its first frames fade from black)
    let id = q.video_tracks[0].item_at(t).unwrap().id;
    s.state.selection = vec![id];
    id
}

fn lumetri_text(s: &Session, clip: ClipId, p: &str) -> String {
    let q = s.active_sequence().unwrap();
    let (_, it) = q.find_item(clip).unwrap();
    let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
    match e.param(p).map(|v| &v.value) {
        Some(ParamValue::Text(t)) => t.clone(),
        _ => String::new(),
    }
}

fn mean(img: &filmcraft_render::Image) -> [f32; 3] {
    assert!(img.px.iter().any(|v| *v > 0.01), "blank render");
    let mut m = [0f64; 3];
    for p in img.px.as_chunks::<4>().0 {
        for k in 0..3 {
            m[k] += p[k] as f64;
        }
    }
    let n = (img.px.len() / 4) as f64;
    m.map(|v| (v / n) as f32)
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("filmcraft-color-{}-{name}", std::process::id()));
    d.to_string_lossy().to_string()
}

#[test]
fn import_lut_set_input_and_look_then_undo() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let before = mean(&s.render_program(0.125).unwrap());
    // a LUT that swaps red and blue
    let path = tmp("swap.cube");
    std::fs::write(&path, Lut::from_cube(Lut3d::from_fn(17, |c| [c[2], c[1], c[0]])).to_cube()).unwrap();
    let r = s.execute("lumetri.setInputLut", json!({"path": path})).unwrap();
    let lref = r["lut"].as_str().unwrap().to_string();
    assert!(lref.starts_with("lib:"));
    assert_eq!(s.project.luts.len(), 1);
    assert_eq!(lumetri_text(&s, clip, "input_lut"), lref);
    let after = mean(&s.render_program(0.125).unwrap());
    assert!((after[0] - before[2]).abs() < 0.02 && (after[2] - before[0]).abs() < 0.02, "{before:?} → {after:?}");
    // importing the same file again reuses the library entry
    let again = s.execute("lut.import", json!({"path": path})).unwrap();
    assert_eq!(again["reused"], true);
    // Input LUT section switch: Basic Correction off bypasses it
    s.execute("lumetri.setSection", json!({"section": "basic", "on": false})).unwrap();
    let off = mean(&s.render_program(0.125).unwrap());
    assert!((off[0] - before[0]).abs() < 0.01, "{off:?} vs {before:?}");
    s.execute("lumetri.setSection", json!({"section": "basic"})).unwrap();
    // built-in look by reference
    s.execute("lumetri.setLook", json!({"lut": "builtin:look-monochrome"})).unwrap();
    let mono = mean(&s.render_program(0.125).unwrap());
    assert!((mono[0] - mono[2]).abs() < 0.03, "{mono:?}");
    assert!(s.execute("lumetri.setLook", json!({"lut": "lib:nope"})).is_err());
    // the library and the references survive save/load
    let lib = s.execute("lut.list", json!({})).unwrap();
    assert_eq!(lib["library"].as_array().unwrap().len(), 1);
    assert!(lib["builtin"].as_array().unwrap().iter().any(|b| b["ref"] == "builtin:slog3-sgamut3cine-to-rec709"));
    let js = serde_json::to_string(&*s.project).unwrap();
    let back: filmcraft_project::Project = serde_json::from_str(&js).unwrap();
    assert_eq!(back.luts, s.project.luts);
    // undo the look, the section toggles and the input LUT
    for _ in 0..4 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(lumetri_text(&s, clip, "look_lut"), "");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn export_builtin_and_library_luts() {
    let mut s = demo();
    for (fmt, ext) in [("cube", "cube"), ("3dl", "3dl")] {
        let path = tmp(&format!("slog3.{ext}"));
        s.execute("lut.export", json!({"lut": "builtin:slog3-sgamut3cine-to-rec709", "path": path, "format": fmt})).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let back = Lut::parse(&text, filmcraft_color::LutFormat::from_path(&path)).unwrap();
        let orig = filmcraft_render::luts::resolve(None, "builtin:slog3-sgamut3cine-to-rec709").unwrap();
        for c in [[0.4, 0.4, 0.4], [0.6, 0.3, 0.2]] {
            let (a, b) = (orig.apply(c), back.apply(c));
            assert!((0..3).all(|k| (a[k] - b[k]).abs() < 2e-3), "{fmt}: {a:?} vs {b:?}");
        }
        // round trip through the library
        let r = s.execute("lut.import", json!({"path": path})).unwrap();
        assert!(r["ref"].as_str().unwrap().starts_with("lib:"));
        let _ = std::fs::remove_file(&path);
    }
    assert_eq!(s.project.luts.len(), 2);
    let id = s.project.luts[0].id.clone();
    s.execute("lut.remove", json!({"id": id})).unwrap();
    assert_eq!(s.project.luts.len(), 1);
    assert!(s.execute("lut.import", json!({"path": "/nonexistent.cube"})).is_err());
}

#[test]
fn set_param_fills_in_parameters_missing_from_old_instances() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    // simulate an instance saved before the section switches existed
    s.edit_sequence("strip", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).unwrap();
        let e = it.effects.iter_mut().find(|e| e.effect == "lumetri").unwrap();
        e.params.remove("vignette_on");
        Ok(())
    })
    .unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": "lumetri", "param": "vignette_on", "value": false})).unwrap();
}

#[test]
fn apply_match_grades_the_clip_towards_the_reference() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let q = s.active_sequence().unwrap();
    // reference: the middle of the last clip on V1 (a different shot)
    let other = q.video_tracks[0].items.iter().rfind(|i| i.id != clip).unwrap();
    let reference = other.start + filmcraft_time::Tick(other.duration.0 / 2);
    let r = s.execute("lumetri.applyMatch", json!({"referenceTime": reference.0, "faceDetection": true})).unwrap();
    let (before, after) = (r["distanceBefore"].as_f64().unwrap(), r["distanceAfter"].as_f64().unwrap());
    assert!(after < before * 0.8, "match improves the statistics distance: {r}");
    let q = s.active_sequence().unwrap();
    let e = q.find_item(clip).unwrap().1.effects.iter().find(|e| e.effect == "lumetri").unwrap().clone();
    let moved = ["wheel_shadows", "wheel_midtones", "wheel_highlights"]
        .iter()
        .any(|w| e.param(w).and_then(|p| p.value.as_vec2()).is_some_and(|v| v.x.abs() + v.y.abs() > 1e-3));
    assert!(moved, "{r}");
    // one undo step
    s.execute("edit.undo", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let e = q.find_item(clip).unwrap().1.effects.iter().find(|e| e.effect == "lumetri").unwrap();
    assert_eq!(e.param("wheel_midtones").and_then(|p| p.value.as_vec2()).map(|v| v.x), Some(0.0));
    // a reference inside the clip itself is refused
    let inside = s.playhead();
    assert!(s.execute("lumetri.applyMatch", json!({"referenceTime": inside.0})).is_err());
    assert!(s.execute("lumetri.applyMatch", json!({})).is_err());
}

#[test]
fn interpret_footage_and_sequence_colour_settings() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let item = s.active_sequence().unwrap().find_item(clip).unwrap().1.item;
    let sdr = mean(&s.render_program(0.125).unwrap());
    // metadata: the demo footage is SDR
    let info = s.execute("media.colorInfo", json!({"item": item.0})).unwrap();
    assert_eq!(info["override"], serde_json::Value::Null);
    assert_eq!(info["hdr"], false);
    // interpret it as S-Log3: decoded as log (lifted signal → brighter scene light), tone mapped
    let r = s.execute("clip.interpretFootage", json!({"colorSpace": "slog3-sgamut3cine"})).unwrap();
    assert_eq!(r["items"][0], item.0);
    let info = s.execute("media.colorInfo", json!({"item": item.0})).unwrap();
    assert_eq!(info["effective"], "slog3-sgamut3cine");
    assert_eq!(info["hdr"], true);
    let log = mean(&s.render_program(0.125).unwrap());
    assert!((log[0] - sdr[0]).abs() + (log[1] - sdr[1]).abs() > 0.02, "{sdr:?} vs {log:?}");
    assert!(log.iter().all(|v| *v <= 1.0 + 1e-3), "tone mapped into SDR: {log:?}");
    assert!(s.execute("clip.interpretFootage", json!({"colorSpace": "nope"})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    let back = mean(&s.render_program(0.125).unwrap());
    assert!((back[0] - sdr[0]).abs() < 1e-4, "undo restores the metadata interpretation");
    // a PQ sequence: SDR media keeps its values in working space; the monitor shows the same SDR
    let r = s.execute("sequence.colorSettings", json!({"workingSpace": "Rec. 2100 PQ"})).unwrap();
    assert_eq!(r["workingSpace"], "rec2100-pq");
    assert_eq!(s.active_sequence().unwrap().settings.working_space, "Rec. 2100 PQ");
    let work = mean(&s.render_program_working(0.125).unwrap());
    let disp = mean(&s.render_program(0.125).unwrap());
    assert!(work.iter().zip(&sdr).all(|(a, b)| (a - b).abs() < 0.08), "BT.2020 working values ≈ BT.709 SDR values: {work:?} vs {sdr:?}");
    assert!(disp.iter().zip(&sdr).all(|(a, b)| (a - b).abs() < 0.08), "display transform: {disp:?} vs {sdr:?}");
    let spaces = s.execute("color.spaces", json!({})).unwrap();
    assert_eq!(spaces["colorSpaces"].as_array().unwrap().len(), filmcraft_color::ColorSpace::ALL.len());
    assert!(s.execute("sequence.colorSettings", json!({"workingSpace": "xyz"})).is_err());
    // the HLG to SDR choice: a wrong type or name is refused and keeps the stored choice
    let hlg = |s: &Session| s.active_sequence().unwrap().settings.color.hlg_sdr;
    assert_eq!(s.execute("sequence.colorSettings", json!({"hlgSdr": "bt2446"})).unwrap()["hlgSdr"], "bt2446");
    for bad in [json!({"hlgSdr": 2446}), json!({"hlgSdr": "nope"})] {
        assert!(s.execute("sequence.colorSettings", bad.clone()).is_err(), "{bad}");
        assert!(s.execute("sequence.settings", bad.clone()).is_err(), "{bad}");
        assert_eq!(hlg(&s), filmcraft_color::HlgSdr::Bt2446, "{bad}");
    }
    s.execute("sequence.colorSettings", json!({"hlgSdr": null})).unwrap();
    assert_eq!(hlg(&s), filmcraft_color::HlgSdr::Bt2446, "null leaves it unchanged");
    s.execute("sequence.settings", json!({"hlgSdr": "ootf"})).unwrap();
    assert_eq!(hlg(&s), filmcraft_color::HlgSdr::Ootf);
}

/// Interpret Footage on a subclip goes to the media its chain of subclips ends in: a subclip of
/// a subclip reaches it as the movie itself and a direct subclip do.
#[test]
fn interpret_footage_through_a_subclip_of_a_subclip_reaches_its_media() {
    let (mut s, media, direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    for item in [direct, nested] {
        let r = s.execute("clip.interpretFootage", json!({"items": [item.0], "pixelAspect": [2, 1]})).unwrap();
        assert_eq!(r["items"], json!([media.0]), "{item:?} stands for the media its chain ends in");
        assert_eq!(r["pixelAspect"], json!([2, 1]));
    }
}

/// An MXF of `pipeline`'s working space exported by us: a 6-frame 320x180 DNxHR colour matte.
fn export_mxf(path: &std::path::Path, pipeline: filmcraft_color::ColorPipeline) {
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
    use filmcraft_time::{FrameRate, Tick, TimeRange};
    let rate = FrameRate::FPS_25;
    let dur = rate.tick_of(6);
    let matte = Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] };
    let src = GeneratorSource::new(matte.clone(), 320, 180, rate, dur);
    let clip = MediaClip {
        media: MediaRef::Generator(matte),
        info: src.info().clone(),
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
    let mut p = Project::new("fixture");
    let item = p.add_item("matte", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let settings = SequenceSettings { width: 320, height: 180, frame_rate: rate, color: pipeline, ..Default::default() };
    let seq = p.new_sequence("s", settings, 1, 0, None);
    let v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, dur), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let settings = filmcraft_export::ExportSettings {
        format: filmcraft_export::Format::MxfOp1a,
        path: path.to_string_lossy().into_owned(),
        include_audio: false,
        ..Default::default()
    };
    let shared: filmcraft_media::SharedSource = std::sync::Arc::new(src);
    let provider = move |id: ItemId| (id == item).then(|| shared.clone());
    filmcraft_export::export(&std::sync::Arc::new(p), seq, &settings, &provider, &Default::default()).unwrap();
}

/// An MXF says its colour with the picture descriptor's labels. HLG and PQ MXFs we export read
/// back as HLG and PQ, not Rec. 709, and so does an ffmpeg-made HLG MXF when ffmpeg is installed.
#[test]
fn mxf_colour_labels_are_read() {
    use filmcraft_color::{ColorPipeline, WorkingSpace};
    let dir = crate::media_test_util::tmp_dir("mxf-colour");
    let mut files = Vec::new();
    for (working, want) in [(WorkingSpace::Rec2100Hlg, "rec2100-hlg"), (WorkingSpace::Rec2100Pq, "rec2100-pq"), (WorkingSpace::Rec709, "rec709")] {
        let path = dir.join(format!("{want}.mxf"));
        export_mxf(&path, ColorPipeline { working, ..ColorPipeline::REC709 });
        files.push((path, want));
    }
    if let Some(ff) = filmcraft_testkit::oracle::ffmpeg_or_skip("mxf colour labels") {
        if filmcraft_testkit::oracle::ffmpeg_has_encoder(&ff, "dnxhd") {
            let path = dir.join("ffmpeg-hlg.mxf");
            let out = std::process::Command::new(&ff)
                .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=25:duration=0.2"])
                // newer ffmpeg labels the file with its frames' colour, not the options below
                .args(["-vf", "setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc"])
                .args(["-c:v", "dnxhd", "-profile:v", "dnxhr_hqx", "-pix_fmt", "yuv422p10le"])
                .args(["-color_primaries", "bt2020", "-color_trc", "arib-std-b67", "-colorspace", "bt2020nc"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(out.status.success(), "ffmpeg HLG DNxHR MXF: {}", String::from_utf8_lossy(&out.stderr));
            files.push((path, "rec2100-hlg"));
        } else {
            filmcraft_testkit::oracle::skip("mxf colour labels", "this ffmpeg has no dnxhd encoder");
        }
    }
    for (path, want) in files {
        let mut s = Session::default();
        let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let info = s.execute("media.colorInfo", json!({"item": r["items"][0]})).unwrap();
        assert_eq!(info["detected"], want, "{}: {info}", path.display());
        assert_eq!(info["hdr"], want != "rec709", "{}: {info}", path.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lumetri_presets_list_apply_and_thumbnails() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let r = s.execute("lumetri.presets", json!({})).unwrap();
    assert_eq!(r["folders"], json!(["Cinematic", "Film Emulation", "Monochrome", "Technical"]));
    let mono = s.execute("lumetri.presets", json!({"folder": "monochrome"})).unwrap();
    assert!(mono["presets"].as_array().unwrap().iter().all(|p| p["folder"] == "Monochrome"));
    // apply: one undo step adding a configured Color Grading at the end of the clip's effects
    let before = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.len();
    let r = s.execute("lumetri.applyPreset", json!({"name": "Neutral Mono"})).unwrap();
    assert_eq!(r["clips"], 1);
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_eq!(it.effects.len(), before + 1);
    let k = it.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    assert_eq!(k + 1, it.effects.len());
    assert_eq!(it.effects[k].param("saturation").unwrap().value, ParamValue::Float(0.0));
    let img = s.render_program(0.25).unwrap();
    let grey = img.px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0.5).all(|p| (p[0] - p[1]).abs() < 0.01 && (p[1] - p[2]).abs() < 0.01);
    assert!(grey, "the program is black and white");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.len(), before);
    assert!(s.execute("lumetri.applyPreset", json!({"name": "No Such Look"})).is_err());
    // thumbnails of a folder, written as a PNG
    let path = tmp("lumetri-presets.png");
    let r = s.execute("lumetri.presetThumbnails", json!({"folder": "Technical", "width": 64, "columns": 3, "path": path})).unwrap();
    let n = r["presets"].as_array().unwrap().len();
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(3 * 68 + 4), Some((n.div_ceil(3) * 40 + 4) as u64)));
    assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
}

#[test]
fn hdr_lumetri_and_mastering_metadata_through_commands() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    s.execute("sequence.colorSettings", json!({"workingSpace": "rec2100-pq"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    let idx = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    // +1 stop doubles the light of the (SDR) clip in the PQ working space: no clipping at
    // 203 cd/m², the HDR working output keeps the values above reference white
    let base = s.render_program_working(0.25).unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "exposure", "value": 1.0})).unwrap();
    let up = s.render_program_working(0.25).unwrap();
    let (m0, m1) = (mean(&base), mean(&up));
    for k in 0..3 {
        assert!((m1[k] / m0[k] - 2.0).abs() < 0.08, "channel {k}: {m0:?} → {m1:?}");
    }
    assert!(up.px.as_chunks::<4>().0.iter().any(|p| p[1] > 1.2), "values above reference white survive");
    // HDR White / HDR Specular / HDR Range are ordinary Color Grading parameters
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "hdr_white", "value": 2000.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "hdr_specular", "value": -50.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "curves_hdr_range", "value": 4000.0})).unwrap();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_eq!(it.effects[idx].param("hdr_white").unwrap().value, ParamValue::Float(2000.0));
    // media.colorInfo reports the HDR metadata (none for the demo's generated media)
    let item = it.item;
    let r = s.execute("media.colorInfo", json!({"item": item.0})).unwrap();
    assert!(r["hdrMetadata"].is_null() && r["toneMapPeakNits"].is_null(), "{r}");
}

/// Records the files a session writes, and has no others.
#[derive(Default)]
struct WrittenFiles(std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>);

impl Services for WrittenFiles {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.0.lock().unwrap().get(path).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(path.into(), data.to_vec());
        Ok(())
    }
}

#[test]
fn preset_thumbnails_are_written_through_the_host_and_no_wider_than_the_presets() {
    let files = std::sync::Arc::new(WrittenFiles::default());
    let mut s = Session::new(files.clone());
    s.execute("file.openDemoProject", json!({})).unwrap();
    // The PNG goes through `Services`, not straight to the disk.
    let path = "/virtual/lumetri-grid.png";
    s.execute("lumetri.presetThumbnails", json!({"folder": "Technical", "width": 64, "path": path})).unwrap();
    assert!(files.read_file(path).unwrap().starts_with(b"\x89PNG"));
    assert!(!std::path::Path::new(path).exists());
    // Asking for more columns than there are presets lays them out in one row.
    let n = filmcraft_render::lumetri_presets::presets().len();
    let r = s.execute("lumetri.presetThumbnails", json!({"width": 16, "columns": 32})).unwrap();
    assert_eq!(r["columns"].as_u64(), Some(n as u64));
    assert_eq!(r["width"].as_u64(), Some((n * (16 + 4) + 4) as u64));
}

/// Output options that put BT.709 in the H.264 SPS (VUI) and the MP4 `colr` box. `setparams` only
/// retags frames, and FFmpeg 4.1's libx264 then writes no VUI colour description at all.
const TAGGED_BT709: [&str; 10] = [
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-colorspace",
    "bt709",
    "-x264-params",
    "colorprim=bt709:transfer=bt709:colormatrix=bt709",
    "-movflags",
    "+write_colr",
];

/// `media.colorInfo` says which `metadata` values no tag in the file gave. An untagged ffmpeg H.264
/// file and one tagged BT.709 give the same `metadata`; `assumed` tells them apart.
#[test]
fn color_info_says_which_values_no_tag_gave() {
    let Some(ffmpeg) = filmcraft_testkit::oracle::ffmpeg_or_skip("color_info_assumed") else { return };
    let dir = filmcraft_testkit::fixtures_dir("engine/color-assumed");
    let make = |name: &str, filter: &[&str]| {
        filmcraft_testkit::fixtures::generate(&dir.join(name), |tmp| {
            std::process::Command::new(&ffmpeg)
                .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=25:duration=0.2"])
                .args(filter)
                .args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"])
                .arg(tmp)
                .status()
                .is_ok_and(|s| s.success())
        })
    };
    let skip = |name: &str| filmcraft_testkit::oracle::skip("color_info_assumed", &format!("ffmpeg could not write {name}"));
    let Some(untagged) = make("untagged.mp4", &[]) else { return skip("untagged.mp4") };
    let Some(tagged) = make("tagged-vui.mp4", &TAGGED_BT709) else { return skip("tagged-vui.mp4") };
    let mut s = Session::default();
    let mut info = |path: &std::path::Path| {
        let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        s.execute("media.colorInfo", json!({"item": r["items"][0]})).unwrap()
    };
    let (untagged, tagged) = (info(&untagged), info(&tagged));
    assert_eq!(untagged["metadata"], tagged["metadata"], "the same values for decoding");
    assert_eq!(untagged["assumed"], json!({"matrix": true, "transfer": true, "primaries": true}), "{untagged}");
    assert_eq!(tagged["assumed"], json!({"matrix": false, "transfer": false, "primaries": false}), "{tagged}");
    // generated media doesn't say
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let item = s.active_sequence().unwrap().find_item(clip).unwrap().1.item;
    assert_eq!(s.execute("media.colorInfo", json!({"item": item.0})).unwrap()["assumed"], serde_json::Value::Null);
}

/// Linear premultiplied pixels to encoded RGB (sRGB transfer), for comparing renders as the
/// viewer sees them.
fn encoded(img: &filmcraft_render::Image) -> Vec<[f32; 3]> {
    use filmcraft_color::linear_to_srgb;
    img.px.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]].map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))).collect()
}

#[test]
fn export_cube_gives_the_render_when_applied_to_the_ungraded_frame() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    for (param, value) in [("exposure", 0.5), ("contrast", 20.0), ("saturation", 140.0), ("temperature", 25.0), ("vignette_amount", -2.0), ("sharpen", 50.0)] {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": "lumetri", "param": param, "value": value})).unwrap();
    }
    let undo = s.history.undo.len();
    let path = tmp("grade.cube");
    let r = s.execute("lumetri.exportCube", json!({"path": path, "size": 33})).unwrap();
    assert_eq!((r["clip"].as_u64(), r["size"].as_u64()), (Some(clip.0), Some(33)), "{r}");
    assert_eq!(r["leftOut"], json!(["Vignette", "Sharpen"]), "what a LUT cannot hold is named");
    assert_eq!(s.history.undo.len(), undo, "exporting changes nothing in the project");
    let lut = Lut3d::parse_cube(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(lut.size, 33);
    // the render without the vignette and sharpen, and the ungraded render the table is applied to
    let render = |s: &mut Session, edit: &dyn Fn(&mut filmcraft_project::EffectInstance)| {
        s.edit_sequence("probe", |q, _, _| {
            let (_, it) = q.find_item_mut(clip).unwrap();
            edit(it.effects.iter_mut().find(|e| e.effect == "lumetri").unwrap());
            Ok(())
        })
        .unwrap();
        s.render_program(0.125).unwrap()
    };
    let graded = render(&mut s, &|e| {
        for k in ["vignette_amount", "sharpen"] {
            e.params.get_mut(k).unwrap().value = ParamValue::Float(0.0);
        }
    });
    let plain = render(&mut s, &|e| e.enabled = false);
    let (want, base) = (encoded(&graded), encoded(&plain));
    assert!(want.iter().zip(&base).any(|(a, b)| (a[0] - b[0]).abs() > 0.05), "the grade changes the picture");
    let (mut sum, mut worst) = (0.0f32, 0.0f32);
    for (w, b) in want.iter().zip(&base) {
        let got = lut.apply(*b);
        for k in 0..3 {
            let d = (w[k] - got[k]).abs();
            sum += d;
            worst = worst.max(d);
        }
    }
    let mean_err = sum / (want.len() * 3) as f32;
    assert!(mean_err < 1.5 / 255.0 && worst < 12.0 / 255.0, "mean {mean_err}, worst {worst}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn export_cube_exports_an_apply_match_result_and_refuses_what_it_cannot() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let path = tmp("nolumetri.cube");
    // no Color Grading on the clip: nothing to export, and the command does not add one
    assert!(s.execute("lumetri.exportCube", json!({"path": path})).is_err());
    assert!(s.execute("lumetri.exportCube", json!({"clip": clip.0, "path": path})).is_err());
    assert!(!std::path::Path::new(&path).exists());
    // a malformed `clip` is an error, not the selection's clip
    assert!(s.execute("lumetri.exportCube", json!({"clip": "x", "path": path})).is_err());
    let q = s.active_sequence().unwrap();
    let other = q.video_tracks[0].items.iter().rfind(|i| i.id != clip).unwrap();
    let reference = other.start + filmcraft_time::Tick(other.duration.0 / 2);
    s.execute("lumetri.applyMatch", json!({"referenceTime": reference.0})).unwrap();
    let path = tmp("match.cube");
    let r = s.execute("lumetri.exportCube", json!({"path": path, "size": 17})).unwrap();
    assert_eq!(r["leftOut"], json!([]), "{r}");
    let lut = Lut3d::parse_cube(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let grey = lut.apply([0.5, 0.5, 0.5]);
    assert!((0..3).any(|k| (grey[k] - 0.5).abs() > 0.002), "the match grades: {grey:?}");
    // a Color Grading that is switched off is not a grade to export
    let set_enabled = |s: &mut Session, on: bool| {
        s.edit_sequence("toggle", |q, _, _| {
            let (_, it) = q.find_item_mut(clip).unwrap();
            it.effects.iter_mut().for_each(|e| e.enabled = on);
            Ok(())
        })
        .unwrap();
    };
    set_enabled(&mut s, false);
    assert!(s.execute("lumetri.exportCube", json!({"clip": clip.0, "path": path})).is_err());
    set_enabled(&mut s, true);
    // hostile parameters
    for params in
        [json!({"path": path, "size": 1}), json!({"path": path, "size": 66}), json!({"path": path, "size": -3}), json!({"path": path, "size": 4.5}), json!({})]
    {
        assert!(s.execute("lumetri.exportCube", params.clone()).is_err(), "{params}");
    }
    assert!(s.execute("lumetri.exportCube", json!({"path": "/nonexistent-dir/x.cube"})).is_err());
    // a wide-gamut sequence grades in another pipeline: refused, not wrong
    s.execute("sequence.colorSettings", json!({"wideGamut": true})).unwrap();
    assert!(s.execute("lumetri.exportCube", json!({"path": path})).is_err());
    std::fs::remove_file(&path).ok();
}

#[test]
fn export_cube_goes_through_the_host_and_refuses_a_masked_lumetri() {
    use filmcraft_project::{Mask, MaskPath};
    let files = std::sync::Arc::new(WrittenFiles::default());
    let mut s = Session::new(files.clone());
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = pick_clip(&mut s);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": "lumetri", "param": "exposure", "value": 0.5})).unwrap();
    let path = "/virtual/grade.cube";
    s.execute("lumetri.exportCube", json!({"path": path, "size": 9})).unwrap();
    assert!(files.read_file(path).unwrap().starts_with(b"TITLE"));
    assert!(!std::path::Path::new(path).exists());
    // a LUT has no spatial input: a masked Color Grading is an error, not a whole-frame grade
    s.edit_sequence("mask", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).unwrap();
        it.effects.iter_mut().filter(|e| e.effect == "lumetri").for_each(|e| e.masks.push(Mask::new("m", MaskPath::rect(0.0, 0.0, 100.0, 100.0))));
        Ok(())
    })
    .unwrap();
    let other = "/virtual/masked.cube";
    assert!(s.execute("lumetri.exportCube", json!({"path": other})).is_err());
    assert!(files.read_file(other).is_err());
}

/// Park the playhead in the middle of `clip` (past the fade from black).
fn playhead_mid(s: &mut Session, clip: ClipId) {
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    s.execute("playhead.set", json!({"time": (it.start + filmcraft_time::Tick(it.duration.0 / 2)).0})).unwrap();
}

/// The linear colour of `clip` at the playhead around `(x, y)`, as the Program monitor shows it.
fn sample_at(s: &Session, clip: ClipId, x: f64, y: f64) -> [f32; 3] {
    let seq = s.state.active_sequence.unwrap();
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let opts = filmcraft_render::RenderOptions { scale: 0.5, working_output: true, ..Default::default() };
    let img = filmcraft_render::render_clip(&s.project, seq, clip, s.playhead(), opts, &provider).unwrap();
    super::color::sample_linear(&img, x, y).unwrap()
}

/// The demo's first clip showing its Color Matte in `color`, the playhead in its middle (past the
/// fade from black), Lumetri applied; returns the clip and the Lumetri's index.
fn matte_clip_with_lumetri(s: &mut Session, color: &str) -> (ClipId, usize) {
    let clip = pick_clip(s);
    let matte = *s.project.items.iter().find(|(_, i)| i.name == "Color Matte").unwrap().0;
    s.execute("project.matteColor", json!({"item": matte.0, "color": color})).unwrap();
    s.edit_sequence("test", |q, _, _| {
        q.find_item_mut(clip).unwrap().1.item = matte;
        Ok(())
    })
    .unwrap();
    playhead_mid(s, clip);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    let idx = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    (clip, idx)
}

#[test]
fn hsl_key_color_pickers_set_add_and_remove_the_picked_point() {
    let mut s = demo();
    let (clip, idx) = matte_clip_with_lumetri(&mut s, "#d06020");
    let set = |s: &mut Session, k: &str, v: serde_json::Value| {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": k, "value": v})).unwrap();
    };
    // HSL Secondary's own correction does not move the pick: it is read before the key
    set(&mut s, "hsl_hue_shift", json!(120.0));
    let (x, y) = (0.4, 0.5);
    let r = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": x, "y": y})).unwrap();
    let hue = r["hsl_hue"].as_f64().unwrap();
    assert!((10.0..35.0).contains(&hue), "an orange hue: {r}");
    let steps = s.history.undo.len();
    let again = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": x, "y": y})).unwrap();
    assert_eq!(r, again, "picking the same spot again keeps the key");
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "remove", "color": [0.05, 0.1, 0.8]})).unwrap();
    assert_eq!(s.history.undo.len(), steps, "a pick that keeps the key (or removes a colour it never had) is no edit");
    // the picked point is in the key (White/Black view)
    set(&mut s, "hsl_show_mask", json!(3));
    let key_at = |s: &Session| sample_at(s, clip, x, y)[1];
    assert!(key_at(&s) > 0.95, "keyed: {}", key_at(&s));
    let param = |s: &Session, k: &str| s.active_sequence().unwrap().find_item(clip).unwrap().1.effects[idx].param(k).and_then(|p| p.value.as_f64());
    assert_eq!(s.active_sequence().unwrap().find_item(clip).unwrap().1.effects[idx].param("hsl_on").and_then(|p| p.value.as_bool()), Some(true));
    // Remove takes it out again, Add brings it back
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "remove", "x": x, "y": y})).unwrap();
    assert!(key_at(&s) < 0.05, "removed: {}", key_at(&s));
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "add", "x": x, "y": y})).unwrap();
    assert!(key_at(&s) > 0.95, "added: {}", key_at(&s));
    // a given colour: a blue moves the hue there
    let b = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "color": [0.05, 0.1, 0.8]})).unwrap();
    assert!((200.0..250.0).contains(&b["hsl_hue"].as_f64().unwrap()), "{b}");
    // one undo step per pick
    for _ in 0..3 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(param(&s, "hsl_hue"), r["hsl_hue"].as_f64());
    // the Show Mask change and the Set pick
    for _ in 0..2 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(param(&s, "hsl_hue"), Some(0.0), "back to the default key");
    // hostile parameters are refused, nothing changes
    for p in [
        json!({"clip": clip.0, "color": [0.2, 0.2, 0.2]}),
        json!({"clip": clip.0, "mode": "invert", "color": [0.2, 0.2, 0.2]}),
        json!({"clip": clip.0, "mode": 3}),
        json!({"clip": clip.0, "mode": "set", "color": [0.2, 0.2]}),
        json!({"clip": clip.0, "mode": "set", "color": ["a", 0.2, 0.2]}),
        json!({"clip": clip.0, "mode": "set", "color": "red"}),
        json!({"clip": clip.0, "mode": "set", "color": [0.2, 1e300, 0.2]}),
        json!({"clip": clip.0, "mode": "set", "x": "left"}),
        // a `clip` that is not a clip id is refused, not read as the selected clip
        json!({"clip": "invalid", "mode": "set", "color": [0.2, 0.2, 0.2]}),
        json!({"clip": {"id": clip.0}, "mode": "set", "color": [0.2, 0.2, 0.2]}),
        json!({"clip": clip.0 as f64 + 0.7, "mode": "set", "color": [0.2, 0.2, 0.2]}),
    ] {
        assert!(s.execute("lumetri.hslKey", p.clone()).is_err(), "{p}");
    }
    assert_eq!(param(&s, "hsl_hue"), Some(0.0));
}

#[test]
fn hsl_key_color_picker_keyframes_an_animated_slider() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    let idx = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "hsl_hue", "value": 300.0, "keyframe": true})).unwrap();
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "color": [0.05, 0.6, 0.05]})).unwrap();
    let q = s.active_sequence().unwrap();
    let it = q.find_item(clip).unwrap().1;
    let hue = it.effects[idx].param("hsl_hue").unwrap();
    assert_eq!(hue.keyframes.len(), 1, "the keyframe at the playhead takes the new value");
    assert!((90.0..150.0).contains(&hue.f64_at(it.source_time_at(s.playhead()))), "a green hue");
}

#[test]
fn hsl_key_color_picker_samples_where_motion_places_the_clip() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let matte = *s.project.items.iter().find(|(_, i)| i.name == "Color Matte").unwrap().0;
    // a picture whose hue changes across the frame: a 4-Color Gradient of four saturated colours
    let mut grad = filmcraft_project::find_effect("four_color_gradient").unwrap().instance();
    for (k, c) in [("c1", [0.8, 0.1, 0.1, 1.0]), ("c2", [0.1, 0.8, 0.1, 1.0]), ("c3", [0.1, 0.1, 0.8, 1.0]), ("c4", [0.8, 0.8, 0.1, 1.0])] {
        grad.params.get_mut(k).unwrap().value = ParamValue::Color(c);
    }
    let (w, h) = {
        let q = s.active_sequence().unwrap();
        (q.settings.width as f64, q.settings.height as f64)
    };
    s.edit_sequence("test", |q, _, _| {
        let it = q.find_item_mut(clip).unwrap().1;
        it.item = matte;
        it.effects.insert(0, grad);
        // Motion: half size, in the top left quarter of the frame
        let m = it.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
        m.params.insert("scale".into(), filmcraft_project::Param::new(ParamValue::Float(50.0)));
        m.params.insert("position".into(), filmcraft_project::Param::new(ParamValue::Vec2(filmcraft_geom::Vec2::new(w / 4.0, h / 4.0))));
        Ok(())
    })
    .unwrap();
    playhead_mid(&mut s, clip);
    // Lumetri goes at the end of the stack, after the gradient and the intrinsic Motion (#1879);
    // the renderer still applies Motion after it
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    let effects = &s.active_sequence().unwrap().find_item(clip).unwrap().1.effects;
    let idx = effects.iter().position(|e| e.effect == "lumetri").unwrap();
    assert_eq!(idx + 1, effects.len(), "Lumetri ends the stack");
    // the colour the Program monitor shows at a point on the placed clip (default Lumetri: neutral)
    let (x, y) = (0.15, 0.2);
    let shown = sample_at(&s, clip, x, y);
    // picking that point keys the same hue as picking the colour shown there
    let by_point = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": x, "y": y})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let by_color = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "color": shown})).unwrap();
    let picked: Vec<f64> = by_point["color"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    for (p, s) in picked.iter().zip(shown) {
        assert!((p - f64::from(s)).abs() < 0.01, "sampled where it was clicked: {picked:?} vs {shown:?}");
    }
    let (a, b) = (by_point["hsl_hue"].as_f64().unwrap(), by_color["hsl_hue"].as_f64().unwrap());
    let d = (a - b).rem_euclid(360.0);
    assert!(d.min(360.0 - d) < 1.0, "the same key: {by_point} vs {by_color}");
    // outside the placed clip there is nothing to pick
    assert!(s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": 0.8, "y": 0.8})).is_err(), "nothing to pick outside the placed clip");
}

#[test]
fn hsl_key_color_picker_needs_the_playhead_on_the_clip() {
    let mut s = demo();
    let (clip, idx) = matte_clip_with_lumetri(&mut s, "#d06020");
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let param = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effects[idx].param("hsl_hue").and_then(|p| p.value.as_f64());
    let before = param(&s);
    // past the clip's last frame (and at its end, which is outside it) a point pick is refused,
    // rather than sampling the clip's last frame, which is not the picture clicked
    for t in [it.end(), it.end() + filmcraft_time::Tick(it.duration.0 / 2)] {
        s.execute("playhead.set", json!({"time": t.0})).unwrap();
        let r = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": 0.4, "y": 0.5}));
        assert!(r.is_err(), "playhead at {t:?}: {r:?}");
        assert_eq!(param(&s), before, "nothing changes");
    }
    // a given colour needs no picture
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "color": [0.05, 0.1, 0.8]})).unwrap();
    // and back on the clip the point pick works
    playhead_mid(&mut s, clip);
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": 0.4, "y": 0.5})).unwrap();
}

#[test]
fn hsl_key_color_picker_refused_leaves_no_lumetri_behind() {
    let mut s = demo();
    let clip = pick_clip(&mut s);
    let (w, h) = {
        let q = s.active_sequence().unwrap();
        (q.settings.width as f64, q.settings.height as f64)
    };
    // a clip without Lumetri, at half size in the top left quarter: the bottom right is empty
    s.edit_sequence("test", |q, _, _| {
        let it = q.find_item_mut(clip).unwrap().1;
        it.effects.retain(|e| e.effect != "lumetri");
        let m = it.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
        m.params.insert("scale".into(), filmcraft_project::Param::new(ParamValue::Float(50.0)));
        m.params.insert("position".into(), filmcraft_project::Param::new(ParamValue::Vec2(filmcraft_geom::Vec2::new(w / 4.0, h / 4.0))));
        Ok(())
    })
    .unwrap();
    playhead_mid(&mut s, clip);
    let effects = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.clone();
    let (before, undo) = (effects(&s), s.history.undo.len());
    // a transparent point is refused before Lumetri is applied: no revision of the project with it
    // exists for autosave to write
    s.saved_revision = s.revision;
    let revision = s.revision;
    for mode in ["set", "add", "remove"] {
        assert!(s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": mode, "x": 0.8, "y": 0.8})).is_err(), "{mode}");
        assert_eq!(effects(&s), before, "no Lumetri added: {mode}");
        assert_eq!(s.history.undo.len(), undo, "no undo step: {mode}");
        assert!(s.revision == revision && !s.is_dirty(), "a refused pick never edits the project: {mode}");
    }
    // a point on the placed picture applies Lumetri where effects.apply puts it, at the end
    s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": 0.15, "y": 0.2})).unwrap();
    let after = effects(&s);
    let idx = after.iter().position(|e| e.effect == "lumetri").expect("Lumetri applied");
    assert_eq!(idx + 1, after.len(), "Lumetri ends the stack");
    assert_eq!(after[idx].param("hsl_on").map(|p| &p.value), Some(&ParamValue::Bool(true)));
    // applying Lumetri and setting the key is one undo step: one Undo leaves no Lumetri behind
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step for the first pick");
    assert_eq!(s.undo().as_deref(), Some("HSL Key Color"));
    assert_eq!(effects(&s), before, "Undo removes the key and the Lumetri it applied");
}

/// A mask on the Color Grading effect mixes the graded picture back towards the original after the
/// key, so the pick samples the clip without it: a point outside the mask keys the graded colour.
#[test]
fn hsl_key_color_picker_samples_without_the_grades_own_mask() {
    let mut s = demo();
    let (clip, idx) = matte_clip_with_lumetri(&mut s, "#d06020");
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "exposure", "value": 2.0})).unwrap();
    let pick = |s: &mut Session| {
        let r = s.execute("lumetri.hslKey", json!({"clip": clip.0, "mode": "set", "x": 0.8, "y": 0.8})).unwrap();
        r["color"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<f64>>()
    };
    let unmasked = pick(&mut s);
    s.execute("edit.undo", json!({})).unwrap();
    // a small mask in the top left corner, away from the picked point
    s.execute("masks.add", json!({"clip": clip.0, "effect": idx, "shape": "ellipse", "center": [100, 100], "size": [80, 80]})).unwrap();
    let masked = pick(&mut s);
    for (a, b) in masked.iter().zip(&unmasked) {
        assert!((a - b).abs() < 1e-3, "the mask does not change the sample: {masked:?} vs {unmasked:?}");
    }
}

/// Color Grading on an adjustment layer keys the picture it grades: the tracks below it, graded up
/// to HSL Secondary. A point pick there reads that composite instead of failing on the layer's own
/// empty picture.
#[test]
fn hsl_key_color_picker_on_an_adjustment_layer_reads_the_tracks_below() {
    let mut s = demo();
    let (clip, _) = matte_clip_with_lumetri(&mut s, "#d06020");
    let start = s.active_sequence().unwrap().find_item(clip).unwrap().1.start;
    let item = s.execute("file.newAdjustmentLayer", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap();
    let layer = s.execute("timeline.place", json!({"item": item, "track": "V3", "time": start.0})).unwrap()["clips"][0].as_u64().unwrap();
    s.execute("effects.apply", json!({"clips": [layer], "effect": "lumetri"})).unwrap();
    playhead_mid(&mut s, ClipId(layer));
    let r = s.execute("lumetri.hslKey", json!({"clip": layer, "mode": "set", "x": 0.5, "y": 0.5})).unwrap();
    let hue = r["hsl_hue"].as_f64().unwrap();
    assert!((10.0..35.0).contains(&hue), "the orange matte below is keyed: {r}");
}

/// A hidden track below the adjustment layer is not in the picture it grades, so the pick must not
/// read it.
#[test]
fn hsl_key_color_picker_on_an_adjustment_layer_skips_hidden_tracks_below() {
    let mut s = demo();
    let (clip, _) = matte_clip_with_lumetri(&mut s, "#d06020");
    let start = s.active_sequence().unwrap().find_item(clip).unwrap().1.start;
    let item = s.execute("file.newAdjustmentLayer", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap();
    let place = |s: &mut Session, item: u64, track: &str| {
        s.execute("timeline.place", json!({"item": item, "track": track, "time": start.0})).unwrap()["clips"][0].as_u64().unwrap()
    };
    let cover = s.active_sequence().unwrap().find_item(clip).unwrap().1.item.0;
    let cover = place(&mut s, cover, "V2");
    s.execute("effects.apply", json!({"clips": [cover], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": cover, "effect": "lumetri", "param": "exposure", "value": -3.0})).unwrap();
    let layer = place(&mut s, item, "V3");
    playhead_mid(&mut s, ClipId(layer));
    let pick = |s: &mut Session| {
        let r = s.execute("lumetri.hslKey", json!({"clip": layer, "mode": "set", "x": 0.5, "y": 0.5})).unwrap();
        r["color"][0].as_f64().unwrap()
    };
    let covered = pick(&mut s);
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[1].enabled = false;
    let hidden = pick(&mut s);
    assert!(hidden > covered * 4.0, "V2 hidden, the bright V1 is read: {hidden} against {covered}");
}

/// The pick on an adjustment layer reads the grade before anything mixes it with the picture below
/// (Opacity, its blend mode, a switched-off layer or track, a small or moved frame, a dissolve):
/// Color Grading keys the whole graded picture, so none of them may make it sample the ungraded colour.
#[test]
fn hsl_key_color_picker_on_an_adjustment_layer_reads_the_grade_before_its_mix() {
    let mut s = demo();
    let (clip, _) = matte_clip_with_lumetri(&mut s, "#406080");
    let start = s.active_sequence().unwrap().find_item(clip).unwrap().1.start;
    let item = s.execute("file.newAdjustmentLayer", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap();
    let layer = s.execute("timeline.place", json!({"item": item, "track": "V3", "time": start.0})).unwrap()["clips"][0].as_u64().unwrap();
    s.execute("effects.apply", json!({"clips": [layer], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": layer, "effect": "lumetri", "param": "exposure", "value": 2.0})).unwrap();
    playhead_mid(&mut s, ClipId(layer));
    let pick = |s: &mut Session| -> Vec<f64> {
        let r = s.execute("lumetri.hslKey", json!({"clip": layer, "mode": "set", "x": 0.1, "y": 0.1})).unwrap();
        r["color"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()
    };
    let graded = pick(&mut s);
    let same = |what: &str, c: Vec<f64>| assert!(graded.iter().zip(&c).all(|(a, b)| (a - b).abs() < 1e-3), "{what}: graded {graded:?}, picked {c:?}");
    s.execute("effects.setParam", json!({"clip": layer, "effect": "opacity", "param": "opacity", "value": 10.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": layer, "effect": "opacity", "param": "blend", "value": 4})).unwrap();
    same("faint, other blend mode", pick(&mut s));
    // a small layer moved off the frame: the click is where its frame would not reach
    s.execute("effects.setParam", json!({"clip": layer, "effect": "motion", "param": "position", "value": [-100000.0, -100000.0]})).unwrap();
    if let Some(filmcraft_project::ItemKind::AdjustmentLayer { width, height, .. }) =
        std::sync::Arc::make_mut(&mut s.project).item_mut(filmcraft_project::ItemId(item)).map(|pi| &mut pi.kind)
    {
        (*width, *height) = (32, 18);
    }
    same("small and moved", pick(&mut s));
    let seq = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
    q.find_item_mut(ClipId(layer)).unwrap().1.enabled = false;
    q.video_tracks[2].enabled = false;
    same("switched off", pick(&mut s));
    // (the demo's first clip fades in from black, so the layer fades out)
    s.execute("sequence.applyVideoTransition", json!({"clip": layer, "edge": "out", "frames": 24})).unwrap();
    let end = s.active_sequence().unwrap().find_item(ClipId(layer)).unwrap().1.end();
    s.execute("playhead.set", json!({"time": (end - filmcraft_time::Tick(1)).0})).unwrap();
    assert!(!s.active_sequence().unwrap().video_tracks[2].transitions.is_empty(), "the layer fades out");
    same("fading out", pick(&mut s));
}
