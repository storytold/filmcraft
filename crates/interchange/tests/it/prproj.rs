//! Premiere Pro projects (`.prproj`): export round trips through `craft-prproj`, and what the
//! writer cannot carry is named in the export report.

use crate::support;

use filmcraft_interchange::{ExportOptions, Format, export, import, prproj};
use filmcraft_project::graphic_design::{CharStyle, LayerExtra, StyleRun};
use filmcraft_project::{
    EffectInstance, Interpolation, ItemKind, Keyframe, Label, Marker, MarkerId, MarkerKind, Param, ParamValue, Project, TrackKind, find_effect,
};
use filmcraft_time::{FrameRate, Tick};
use support::*;

fn marker(start: i64, name: &str, rgb: Option<[u8; 3]>) -> Marker {
    Marker {
        url: String::new(),
        author: String::new(),
        custom_color: rgb.map(filmcraft_project::HexColor),
        id: MarkerId(1),
        start: Tick(start),
        duration: Tick::ZERO,
        name: name.into(),
        comment: "note".into(),
        kind: MarkerKind::Comment,
        color: Label::Mango,
        script: None,
    }
}

#[test]
fn a_sequence_round_trips_through_a_premiere_project() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("Edit");
    let bin = p.add_bin("Footage", None);
    let a = media(&mut p, "/m/a.mov", true, true, r);
    p.move_to_bin(&[a], Some(bin));
    if let Some(m) = p.item_mut(a).and_then(|i| i.as_media_mut()) {
        m.markers.push(marker(r.tick_of(24).0, "media hit", None));
    }
    let s = sequence(&mut p, "Cut", r, false);
    let v1 = clip(&mut p, s, TrackKind::Video, 0, a, 0..48, 0);
    let a1 = clip(&mut p, s, TrackKind::Audio, 0, a, 0..48, 0);
    link(&mut p, s, &[v1, a1]);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, a, 48..96, 100);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 40..40 + (16), filmcraft_project::TransitionAlign::CenterAtCut);
    {
        let q = p.sequence_mut(s).unwrap();
        q.markers.push(marker(r.tick_of(12).0, "chapter", Some([0x12, 0x34, 0x56])));
        let (_, clip) = q.find_item_mut(v1).unwrap();
        clip.name = "Shot A".into();
        let motion = clip.effect_mut("motion").unwrap();
        motion.params.insert("position".into(), Param::new(ParamValue::Vec2(filmcraft_geom::Vec2::new(480.0, 270.0))));
        motion.params.insert("scale".into(), Param::new(ParamValue::Float(75.0)));
        motion.params.insert(
            "rotation".into(),
            Param {
                value: ParamValue::Float(0.0),
                keyframes: vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(r.tick_of(24), ParamValue::Float(12.0))],
                text_interpolation: Default::default(),
            },
        );
        let lumetri = find_effect("lumetri").unwrap().instance();
        let mut lumetri = lumetri;
        lumetri.params.get_mut("exposure").unwrap().value = ParamValue::Float(0.5);
        lumetri.params.get_mut("saturation").unwrap().value = ParamValue::Float(120.0);
        clip.effects.push(lumetri);
        let (_, audio) = q.find_item_mut(a1).unwrap();
        audio.effects.iter_mut().find(|e| e.effect == "volume").unwrap().params.get_mut("level").unwrap().value = ParamValue::Float(-6.0);
    }
    let opts = ExportOptions::default();
    let (bytes, report) = export(&p, s, Format::Prproj, &opts).expect("export");
    assert_eq!(&bytes[..2], &[0x1f, 0x8b], "a .prproj is gzip-compressed XML");
    assert!(!report.mentions("not exported"), "{report}");
    let (imp, rep) = import(&bytes, Format::Prproj, Some("/")).expect("import");
    assert!(!rep.mentions("clip skipped"), "{rep}");
    let outer = only_seq(&imp);
    let q = imp.project.sequence(outer).expect("sequence");
    assert_eq!((q.settings.width, q.settings.height), (1920, 1080));
    assert_eq!(q.settings.frame_rate, r);
    assert_eq!(q.settings.sample_rate, 48_000);
    assert_eq!(q.video_tracks[0].items.len(), 2);
    assert_eq!(q.audio_tracks[0].items.len(), 1);
    let (cv, ca) = (&q.video_tracks[0].items[0], &q.audio_tracks[0].items[0]);
    assert!(cv.link.is_some() && cv.link == ca.link, "linked clips stay linked");
    assert_eq!(cv.item, ca.item, "one media item for both");
    assert_eq!((cv.start, cv.duration, cv.source_in), (Tick::ZERO, r.tick_of(48), Tick::ZERO));
    assert_eq!(cv.name, "Shot A");
    let tr = &q.video_tracks[0].transitions;
    assert_eq!(tr.len(), 1);
    assert_eq!(tr[0].effect.effect, "cross_dissolve");
    assert_eq!(tr[0].duration, r.tick_of(16));
    assert_eq!(q.markers.len(), 1);
    assert_eq!(q.markers[0].name, "chapter");
    assert_eq!(q.markers[0].rgb(), [0x12, 0x34, 0x56], "the exact marker colour survives");
    // Motion, Color Grading and the audio level reach the imported clips.
    let motion = cv.effect("motion").expect("motion");
    assert_eq!(motion.vec2_at("position", Tick::ZERO), filmcraft_geom::Vec2::new(480.0, 270.0));
    assert_eq!(motion.f64_at("scale", Tick::ZERO), 75.0);
    assert_eq!(motion.f64_at("rotation", r.tick_of(24)), 12.0);
    let lumetri = cv.effect("lumetri").expect("lumetri");
    assert_eq!(lumetri.f64_at("exposure", Tick::ZERO), 0.5);
    assert_eq!(lumetri.f64_at("saturation", Tick::ZERO), 120.0);
    let volume = ca.effect("volume").expect("volume");
    assert!((volume.f64_at("level", Tick::ZERO) + 6.0).abs() < 0.01, "{}", volume.f64_at("level", Tick::ZERO));
    // Panel: the media item sits in its bin and keeps its media marker.
    let media_item = imp.project.item(cv.item).expect("media item");
    assert!(matches!(media_item.kind, ItemKind::Media(_)));
    let media_markers = media_item.as_media().unwrap().markers.clone();
    assert_eq!(media_markers.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["media hit"]);
    assert!(imp.project.root.children.iter().any(|c| matches!(c, filmcraft_project::BinEntry::Bin(b) if b.name == "Footage")));
}

#[test]
fn exporting_one_sequence_leaves_other_items_behind() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let b = media(&mut p, "/m/b.mov", true, false, r);
    let s = sequence(&mut p, "Wanted", r, false);
    clip(&mut p, s, TrackKind::Video, 0, a, 0..24, 0);
    let other = sequence(&mut p, "Other", r, false);
    clip(&mut p, other, TrackKind::Video, 0, b, 0..24, 0);
    let (bytes, _) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    let (imp, _) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    assert_eq!(imp.sequences.len(), 1);
    assert_eq!(imp.project.item(imp.sequences[0]).unwrap().name, "Wanted");
    assert!(imp.project.items.values().all(|i| i.name != "b.mov" && i.name != "Other"));
}

#[test]
fn export_project_keeps_panel_media_not_on_any_timeline() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let _a = media(&mut p, "/m/a.mov", true, true, r);
    let _s = sequence(&mut p, "Empty", r, false);
    let bytes = prproj::export_project(&p, &ExportOptions::default(), &mut filmcraft_interchange::Report::default()).unwrap();
    let (imp, _) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    assert!(imp.project.items.values().any(|i| i.name == "a.mov"));
    assert!(imp.project.sequences().any(|i| i.name == "Empty"));
}

#[test]
fn graphics_text_and_common_effects_round_trip() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let s = sequence(&mut p, "Cut", r, false);
    let c = clip(&mut p, s, TrackKind::Video, 0, a, 0..24, 0);
    let g = p.add_item("Title", Label::Rose, ItemKind::Graphic { width: 1920, height: 1080, rate: r }, None);
    let title = clip(&mut p, s, TrackKind::Video, 1, g, 0..24, 0);
    let multiply = filmcraft_project::effect::BLEND_MODES.iter().position(|b| *b == "Multiply").unwrap() as u32;
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, graphic) = q.find_item_mut(title).unwrap();
        let mut text = find_effect("graphic_text").unwrap().instance();
        text.params.get_mut("text").unwrap().value = ParamValue::Text("Hello\nWorld".into());
        graphic.effects.push(text);
        let (_, clip) = q.find_item_mut(c).unwrap();
        // Opacity and blend mode.
        let opacity = clip.effect_mut("opacity").unwrap();
        opacity.params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0);
        opacity.params.get_mut("blend").unwrap().value = ParamValue::Choice(multiply);
        // Common standard effects, with a parameter whose Premiere id is not known (Crop Feather).
        let mut blur = find_effect("gaussian_blur").unwrap().instance();
        blur.params.get_mut("blurriness").unwrap().value = ParamValue::Float(12.5);
        blur.params.get_mut("dimensions").unwrap().value = ParamValue::Choice(1);
        blur.params.get_mut("repeat_edge").unwrap().value = ParamValue::Bool(true);
        blur.params.get_mut("blurriness").unwrap().keyframes =
            vec![Keyframe::new(Tick::ZERO, ParamValue::Float(2.0)), Keyframe::new(r.tick_of(12), ParamValue::Float(20.0))];
        clip.effects.push(blur);
        let mut crop = find_effect("crop").unwrap().instance();
        crop.params.get_mut("left").unwrap().value = ParamValue::Float(10.0);
        crop.params.get_mut("feather").unwrap().value = ParamValue::Float(4.0);
        clip.effects.push(crop);
        let mut shadow = find_effect("drop_shadow").unwrap().instance();
        shadow.params.get_mut("opacity").unwrap().value = ParamValue::Float(40.0);
        clip.effects.push(shadow);
    }
    let (bytes, report) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    assert!(!report.mentions("graphic clip"), "{report}");
    assert!(!report.mentions("Gaussian Blur"), "{report}");
    let (imp, rep) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    assert!(!rep.mentions("Gaussian Blur"), "a supported effect is not reported as unrendered: {rep}");
    assert!(!rep.mentions("Opacity"), "{rep}");
    let outer = only_seq(&imp);
    let q = imp.project.sequence(outer).unwrap();
    let media_clip = &q.video_tracks[0].items[0];
    let opacity = media_clip.effect("opacity").expect("opacity");
    assert_eq!(opacity.f64_at("opacity", Tick::ZERO), 50.0);
    assert_eq!(opacity.params["blend"].value, ParamValue::Choice(multiply));
    let blur = media_clip.effect("gaussian_blur").expect("gaussian blur");
    assert_eq!(blur.f64_at("blurriness", Tick::ZERO), 2.0);
    assert_eq!(blur.f64_at("blurriness", r.tick_of(12)), 20.0);
    assert_eq!(blur.params["dimensions"].value, ParamValue::Choice(1));
    assert_eq!(blur.params["repeat_edge"].value, ParamValue::Bool(true));
    let crop = media_clip.effect("crop").expect("crop");
    assert_eq!(crop.f64_at("left", Tick::ZERO), 10.0);
    assert_eq!(crop.f64_at("feather", Tick::ZERO), 4.0, "a parameter without a known Premiere id matches by name");
    let shadow = media_clip.effect("drop_shadow").expect("drop shadow");
    assert!((shadow.f64_at("opacity", Tick::ZERO) - 40.0).abs() < 0.01);
    let graphic_clip = &q.video_tracks[1].items[0];
    assert!(matches!(imp.project.item(graphic_clip.item).map(|i| &i.kind), Some(ItemKind::Graphic { .. })));
    let text = graphic_clip.effect("graphic_text").expect("text layer");
    assert_eq!(text.params["text"].value, ParamValue::Text("Hello\nWorld".into()));
}

fn set_text_param(t: &mut EffectInstance, id: &str, v: ParamValue) {
    if let Some(p) = t.params.get_mut(id) {
        p.value = v;
    }
}

fn styled_headline(r: FrameRate) -> EffectInstance {
    let mut headline = find_effect("graphic_text").unwrap().instance();
    set_text_param(&mut headline, "name", ParamValue::Text("Headline".into()));
    set_text_param(&mut headline, "text", ParamValue::Text("FilmÇraft".into()));
    set_text_param(&mut headline, "font", ParamValue::Text("Georgia".into()));
    set_text_param(&mut headline, "font_style", ParamValue::Text("Bold".into()));
    set_text_param(&mut headline, "size", ParamValue::Float(84.5));
    set_text_param(&mut headline, "align", ParamValue::Choice(1));
    set_text_param(&mut headline, "tracking", ParamValue::Float(25.0));
    set_text_param(&mut headline, "kerning", ParamValue::Bool(false));
    set_text_param(&mut headline, "ligatures", ParamValue::Bool(false));
    set_text_param(&mut headline, "leading", ParamValue::Float(12.0));
    set_text_param(&mut headline, "baseline_shift", ParamValue::Float(-3.0));
    set_text_param(&mut headline, "faux_bold", ParamValue::Bool(true));
    set_text_param(&mut headline, "faux_italic", ParamValue::Bool(true));
    set_text_param(&mut headline, "caps", ParamValue::Choice(1));
    set_text_param(&mut headline, "underline", ParamValue::Bool(true));
    set_text_param(&mut headline, "strikethrough", ParamValue::Bool(true));
    set_text_param(&mut headline, "box_width", ParamValue::Float(800.0));
    set_text_param(&mut headline, "box_height", ParamValue::Float(200.0));
    set_text_param(&mut headline, "vertical", ParamValue::Bool(true));
    // Gradient fill, stroke, second stroke, background and shadow.
    set_text_param(&mut headline, "fill", ParamValue::Bool(true));
    set_text_param(&mut headline, "fill_color", ParamValue::Color([1.0, 0.0, 0.0, 1.0]));
    set_text_param(&mut headline, "fill_kind", ParamValue::Choice(1));
    set_text_param(&mut headline, "gradient_start", ParamValue::Color([0.0, 1.0, 0.0, 0.5]));
    set_text_param(&mut headline, "gradient_end", ParamValue::Color([0.0, 0.0, 1.0, 1.0]));
    set_text_param(&mut headline, "gradient_angle", ParamValue::Float(45.0));
    set_text_param(&mut headline, "gradient_offset", ParamValue::Float(10.0));
    set_text_param(&mut headline, "stroke", ParamValue::Bool(true));
    set_text_param(&mut headline, "stroke_color", ParamValue::Color([0.0, 0.0, 0.0, 1.0]));
    set_text_param(&mut headline, "stroke_width", ParamValue::Float(6.0));
    set_text_param(&mut headline, "stroke_type", ParamValue::Choice(2));
    set_text_param(&mut headline, "stroke2", ParamValue::Bool(true));
    set_text_param(&mut headline, "stroke2_color", ParamValue::Color([1.0, 1.0, 0.0, 1.0]));
    set_text_param(&mut headline, "stroke2_width", ParamValue::Float(12.0));
    set_text_param(&mut headline, "stroke2_type", ParamValue::Choice(1));
    set_text_param(&mut headline, "background", ParamValue::Bool(true));
    set_text_param(&mut headline, "background_color", ParamValue::Color([0.0, 0.0, 0.0, 0.5]));
    set_text_param(&mut headline, "background_opacity", ParamValue::Float(60.0));
    set_text_param(&mut headline, "background_size", ParamValue::Float(16.0));
    set_text_param(&mut headline, "background_radius", ParamValue::Float(8.0));
    set_text_param(&mut headline, "shadow", ParamValue::Bool(true));
    set_text_param(&mut headline, "shadow_color", ParamValue::Color([0.0, 0.0, 0.0, 1.0]));
    set_text_param(&mut headline, "shadow_opacity", ParamValue::Float(80.0));
    set_text_param(&mut headline, "shadow_angle", ParamValue::Float(90.0));
    set_text_param(&mut headline, "shadow_distance", ParamValue::Float(14.0));
    set_text_param(&mut headline, "shadow_size", ParamValue::Float(2.0));
    set_text_param(&mut headline, "shadow_blur", ParamValue::Float(30.0));
    // Transform: static scale, animated position, rotation and opacity.
    set_text_param(&mut headline, "position", ParamValue::Vec2(filmcraft_geom::Vec2::new(960.0, 540.0)));
    set_text_param(&mut headline, "anchor", ParamValue::Vec2(filmcraft_geom::Vec2::new(10.0, 20.0)));
    set_text_param(&mut headline, "scale", ParamValue::Float(120.0));
    set_text_param(&mut headline, "scale_width", ParamValue::Float(50.0));
    set_text_param(&mut headline, "uniform_scale", ParamValue::Bool(false));
    let mut position = Param::new(ParamValue::Vec2(filmcraft_geom::Vec2::new(100.0, 200.0)));
    position.keyframes = vec![
        Keyframe::new(Tick::ZERO, ParamValue::Vec2(filmcraft_geom::Vec2::new(100.0, 200.0))),
        Keyframe::new(r.tick_of(24), ParamValue::Vec2(filmcraft_geom::Vec2::new(900.0, 600.0))),
    ];
    position.keyframes[0].interp = Interpolation::Hold;
    headline.params.insert("position".into(), position);
    let mut rotation = Param::new(ParamValue::Float(0.0));
    rotation.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(r.tick_of(24), ParamValue::Float(15.0))];
    rotation.keyframes[0].interp = Interpolation::Bezier;
    headline.params.insert("rotation".into(), rotation);
    let mut opacity = Param::new(ParamValue::Float(100.0));
    opacity.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(100.0)), Keyframe::new(r.tick_of(24), ParamValue::Float(25.0))];
    headline.params.insert("opacity".into(), opacity);
    // Per-character ranges: font, fill, size, italic, tracking, caps and stroke.
    headline.layer = Some(Box::new(LayerExtra {
        uid: 1,
        runs: vec![
            StyleRun {
                start: 0,
                end: 4,
                style: CharStyle { font: Some("Helvetica".into()), fill: Some([0.0, 1.0, 0.0, 1.0]), size: Some(120.0), ..Default::default() },
            },
            StyleRun {
                start: 4,
                end: 7,
                style: CharStyle { faux_italic: Some(false), tracking: Some(60.0), caps: Some(2), stroke: Some(false), ..Default::default() },
            },
        ],
        pin: None,
        palette_links: Default::default(),
    }));
    headline
}

fn styled_subtitle() -> EffectInstance {
    let mut subtitle = find_effect("graphic_text").unwrap().instance();
    set_text_param(&mut subtitle, "name", ParamValue::Text("Sub".into()));
    set_text_param(&mut subtitle, "text", ParamValue::Text("Second layer".into()));
    set_text_param(&mut subtitle, "font", ParamValue::Text("Inter".into()));
    set_text_param(&mut subtitle, "size", ParamValue::Float(36.0));
    set_text_param(&mut subtitle, "position", ParamValue::Vec2(filmcraft_geom::Vec2::new(960.0, 900.0)));
    subtitle
}

fn assert_headline_text(headline: &EffectInstance) {
    assert_eq!(headline.params["name"].value, ParamValue::Text("Headline".into()));
    assert_eq!(headline.params["text"].value, ParamValue::Text("FilmÇraft".into()));
    assert_eq!(headline.params["font"].value, ParamValue::Text("Georgia".into()));
    assert_eq!(headline.params["font_style"].value, ParamValue::Text("Bold".into()));
    assert_eq!(headline.f64_at("size", Tick::ZERO), 84.5);
    assert_eq!(headline.params["align"].value, ParamValue::Choice(1));
    assert_eq!(headline.f64_at("tracking", Tick::ZERO), 25.0);
    assert_eq!(headline.params["kerning"].value, ParamValue::Bool(false));
    assert_eq!(headline.params["ligatures"].value, ParamValue::Bool(false));
    assert_eq!(headline.f64_at("leading", Tick::ZERO), 12.0);
    assert_eq!(headline.f64_at("baseline_shift", Tick::ZERO), -3.0);
    assert_eq!(headline.params["faux_bold"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["faux_italic"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["caps"].value, ParamValue::Choice(1));
    assert_eq!(headline.params["underline"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["strikethrough"].value, ParamValue::Bool(true));
    assert_eq!(headline.f64_at("box_width", Tick::ZERO), 800.0);
    assert_eq!(headline.f64_at("box_height", Tick::ZERO), 200.0);
    assert_eq!(headline.params["vertical"].value, ParamValue::Bool(true));
}

fn assert_headline_appearance(headline: &EffectInstance) {
    assert_eq!(headline.params["fill"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["fill_color"].value, ParamValue::Color([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(headline.params["fill_kind"].value, ParamValue::Choice(1));
    assert_eq!(headline.params["gradient_start"].value, ParamValue::Color([0.0, 1.0, 0.0, 0.5]));
    assert_eq!(headline.params["gradient_end"].value, ParamValue::Color([0.0, 0.0, 1.0, 1.0]));
    assert_eq!(headline.f64_at("gradient_angle", Tick::ZERO), 45.0);
    assert_eq!(headline.f64_at("gradient_offset", Tick::ZERO), 10.0);
    assert_eq!(headline.params["stroke"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["stroke_color"].value, ParamValue::Color([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(headline.f64_at("stroke_width", Tick::ZERO), 6.0);
    assert_eq!(headline.params["stroke_type"].value, ParamValue::Choice(2));
    assert_eq!(headline.params["stroke2"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["stroke2_color"].value, ParamValue::Color([1.0, 1.0, 0.0, 1.0]));
    assert_eq!(headline.f64_at("stroke2_width", Tick::ZERO), 12.0);
    assert_eq!(headline.params["stroke2_type"].value, ParamValue::Choice(1));
    assert_eq!(headline.params["background"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["background_color"].value, ParamValue::Color([0.0, 0.0, 0.0, 0.5]));
    assert_eq!(headline.f64_at("background_opacity", Tick::ZERO), 60.0);
    assert_eq!(headline.f64_at("background_size", Tick::ZERO), 16.0);
    assert_eq!(headline.f64_at("background_radius", Tick::ZERO), 8.0);
    assert_eq!(headline.params["shadow"].value, ParamValue::Bool(true));
    assert_eq!(headline.params["shadow_color"].value, ParamValue::Color([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(headline.f64_at("shadow_opacity", Tick::ZERO), 80.0);
    assert_eq!(headline.f64_at("shadow_angle", Tick::ZERO), 90.0);
    assert_eq!(headline.f64_at("shadow_distance", Tick::ZERO), 14.0);
    assert_eq!(headline.f64_at("shadow_size", Tick::ZERO), 2.0);
    assert_eq!(headline.f64_at("shadow_blur", Tick::ZERO), 30.0);
}

fn assert_headline_transform(headline: &EffectInstance, r: FrameRate) {
    assert_eq!(headline.vec2_at("position", Tick::ZERO), filmcraft_geom::Vec2::new(100.0, 200.0));
    assert_eq!(headline.vec2_at("anchor", Tick::ZERO), filmcraft_geom::Vec2::new(10.0, 20.0));
    assert_eq!(headline.f64_at("scale", Tick::ZERO), 120.0);
    assert_eq!(headline.f64_at("scale_width", Tick::ZERO), 50.0);
    assert_eq!(headline.params["uniform_scale"].value, ParamValue::Bool(false));
    let position = &headline.params["position"];
    assert_eq!(position.keyframes.len(), 2);
    assert_eq!(position.value_at(r.tick_of(24)), ParamValue::Vec2(filmcraft_geom::Vec2::new(900.0, 600.0)));
    assert_eq!(position.keyframes[0].interp, Interpolation::Hold);
    let rotation = &headline.params["rotation"];
    assert_eq!(rotation.keyframes.len(), 2);
    assert_eq!(rotation.value_at(r.tick_of(24)), ParamValue::Float(15.0));
    assert_eq!(rotation.keyframes[0].interp, Interpolation::Bezier);
    let opacity = &headline.params["opacity"];
    assert_eq!(opacity.keyframes.len(), 2);
    assert_eq!(opacity.value_at(r.tick_of(24)), ParamValue::Float(25.0));
}

fn assert_headline_runs(headline: &EffectInstance) {
    let runs = &headline.layer.as_ref().expect("layer extra").runs;
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!((runs[0].start, runs[0].end), (0, 4));
    assert_eq!(runs[0].style.font.as_deref(), Some("Helvetica"));
    assert_eq!(runs[0].style.fill, Some([0.0, 1.0, 0.0, 1.0]));
    assert_eq!(runs[0].style.size, Some(120.0));
    assert_eq!((runs[1].start, runs[1].end), (4, 7));
    assert_eq!(runs[1].style.faux_italic, Some(false));
    assert_eq!(runs[1].style.tracking, Some(60.0));
    assert_eq!(runs[1].style.caps, Some(2));
    assert_eq!(runs[1].style.stroke, Some(false));
}

#[test]
fn text_layer_styles_transforms_and_keyframes_round_trip() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let s = sequence(&mut p, "Cut", r, false);
    let g = p.add_item("Title", Label::Rose, ItemKind::Graphic { width: 1920, height: 1080, rate: r }, None);
    let title = clip(&mut p, s, TrackKind::Video, 0, g, 0..48, 0);
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, graphic) = q.find_item_mut(title).unwrap();
        graphic.effects.push(styled_headline(r));
        graphic.effects.push(styled_subtitle());
    }
    let (bytes, report) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    assert!(report.mentions("gradient"), "the gradient is Premiere metadata: {report}");
    assert!(report.mentions("second text stroke"), "{report}");
    assert!(!report.mentions("animated Source Text"), "{report}");
    let (imp, rep) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    assert!(!rep.mentions("Source Text"), "{rep}");
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    let graphic = &q.video_tracks[0].items[0];
    let layers: Vec<&EffectInstance> = graphic.effects.iter().filter(|e| e.effect == "graphic_text").collect();
    assert_eq!(layers.len(), 2, "both text layers survive in paint order");
    assert_headline_text(layers[0]);
    assert_headline_appearance(layers[0]);
    assert_headline_transform(layers[0], r);
    assert_headline_runs(layers[0]);
    assert_eq!(layers[1].params["name"].value, ParamValue::Text("Sub".into()));
    assert_eq!(layers[1].params["text"].value, ParamValue::Text("Second layer".into()));
    assert_eq!(layers[1].f64_at("size", Tick::ZERO), 36.0);
    assert_eq!(layers[1].vec2_at("position", Tick::ZERO), filmcraft_geom::Vec2::new(960.0, 900.0));
}

#[test]
fn animated_text_that_premiere_cannot_carry_is_reported() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let s = sequence(&mut p, "Cut", r, false);
    let g = p.add_item("Title", Label::Rose, ItemKind::Graphic { width: 1920, height: 1080, rate: r }, None);
    let title = clip(&mut p, s, TrackKind::Video, 0, g, 0..48, 0);
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, graphic) = q.find_item_mut(title).unwrap();
        let mut text = find_effect("graphic_text").unwrap().instance();
        text.params.get_mut("text").unwrap().keyframes =
            vec![Keyframe::new(Tick::ZERO, ParamValue::Text("One".into())), Keyframe::new(r.tick_of(24), ParamValue::Text("Two".into()))];
        text.params.get_mut("size").unwrap().keyframes =
            vec![Keyframe::new(Tick::ZERO, ParamValue::Float(40.0)), Keyframe::new(r.tick_of(24), ParamValue::Float(80.0))];
        text.params.get_mut("position").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(960.0, 540.0));
        graphic.effects.push(text);
    }
    let (bytes, report) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    assert!(report.mentions("animated Source Text"), "{report}");
    assert!(report.mentions("animated text styling"), "{report}");
    let (imp, _) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    let text = q.video_tracks[0].items[0].effect("graphic_text").expect("text layer");
    assert_eq!(text.params["text"].value, ParamValue::Text("One".into()));
    assert_eq!(text.f64_at("size", Tick::ZERO), 40.0);
}

#[test]
fn unsupported_effects_are_named_in_the_report() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let s = sequence(&mut p, "Cut", r, false);
    let c = clip(&mut p, s, TrackKind::Video, 0, a, 0..24, 0);
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, clip) = q.find_item_mut(c).unwrap();
        clip.effects.push(find_effect("sharpen").unwrap().instance());
    }
    let (_, report) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    assert!(report.mentions("Sharpen"), "{report}");
}

#[test]
fn captions_round_trip_with_their_text_and_timing() {
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack, TrackId};
    let r = FrameRate::FPS_24;
    let mut p = Project::new("P");
    let s = sequence(&mut p, "Cut", r, false);
    {
        let (track_id, first_id, second_id) = (p.alloc_id(), p.alloc_id(), p.alloc_id());
        let seq = p.sequence_mut(s).unwrap();
        let mut track = CaptionTrack::new(TrackId(track_id), "Subtitles".into(), CaptionFormat::Subtitle);
        track.enabled = true;
        track.locked = true;
        track.captions.push(Caption {
            id: filmcraft_project::ClipId(first_id),
            start: r.tick_of(6),
            duration: r.tick_of(18),
            text: "Hello, world\nSecond line".into(),
            speaker: None,
            cue_id: None,
            settings: String::new(),
            script: None,
        });
        track.captions.push(Caption {
            id: filmcraft_project::ClipId(second_id),
            start: r.tick_of(30),
            duration: r.tick_of(12),
            text: "Next".into(),
            speaker: None,
            cue_id: None,
            settings: String::new(),
            script: None,
        });
        seq.caption_tracks.push(track);
    }
    let (bytes, _) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    let (imp, rep) = import(&bytes, Format::Prproj, Some("/")).unwrap();
    assert!(!rep.mentions("caption track"), "{rep}");
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    assert_eq!(q.caption_tracks.len(), 1);
    let track = &q.caption_tracks[0];
    assert_eq!(track.name, "Subtitles");
    assert!(track.locked && track.enabled);
    assert_eq!(track.captions.len(), 2);
    assert_eq!(track.captions[0].text, "Hello, world\nSecond line");
    assert_eq!((track.captions[0].start, track.captions[0].duration), (r.tick_of(6), r.tick_of(18)));
    assert_eq!(track.captions[1].text, "Next");
}

#[test]
fn an_empty_project_is_refused_not_written_as_an_unreadable_file() {
    let p = Project::new("Empty");
    let mut report = filmcraft_interchange::Report::default();
    assert!(prproj::export_project(&p, &ExportOptions::default(), &mut report).is_err());
}
