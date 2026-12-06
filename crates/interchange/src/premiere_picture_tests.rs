//! Hand-written synthetic fixtures. MIT OR Apache-2.0; no private project data.
use super::*;

fn fixture(component: &str, extra: &str) -> String {
    format!(
        r#"<PremiereData>
<Sequence ObjectUID="s"><Name>Example</Name><TrackGroups><TrackGroup><Second ObjectRef="g"/></TrackGroup></TrackGroups></Sequence>
<VideoTrackGroup ObjectID="g"><TrackGroup><FrameRate>10584000000</FrameRate><Tracks><Track ObjectURef="t"/></Tracks></TrackGroup></VideoTrackGroup>
<VideoClipTrack ObjectUID="t"><ClipTrack><Track><Index>0</Index></Track><ClipItems><TrackItems><TrackItem ObjectRef="a"/><TrackItem ObjectRef="b"/></TrackItems></ClipItems><TransitionItems><TrackItems><TrackItem ObjectRef="d"/></TrackItems></TransitionItems></ClipTrack></VideoClipTrack>
<VideoClipTrackItem ObjectID="a"><ClipTrackItem><ComponentOwner><Components ObjectRef="chain"/></ComponentOwner><TrackItem><Start>0</Start><End>{two}</End></TrackItem><SubClip ObjectRef="sa"/><TailTransition ObjectRef="d"/></ClipTrackItem></VideoClipTrackItem>
<VideoClipTrackItem ObjectID="b"><ClipTrackItem><TrackItem><Start>{two}</Start><End>{four}</End></TrackItem><SubClip ObjectRef="sb"/><HeadTransition ObjectRef="d"/></ClipTrackItem></VideoClipTrackItem>
<SubClip ObjectID="sa"><Name>first.mov</Name><Clip ObjectRef="ca"/></SubClip><SubClip ObjectID="sb"><Name>second.mov</Name><Clip ObjectRef="cb"/></SubClip>
<VideoClip ObjectID="ca"><InPoint>0</InPoint><OutPoint>{two}</OutPoint></VideoClip><VideoClip ObjectID="cb"><InPoint>0</InPoint><OutPoint>{two}</OutPoint></VideoClip>
<Media><Title>first.mov</Title><FilePath>first.mov</FilePath></Media><Media><Title>second.mov</Title><FilePath>second.mov</FilePath></Media>
<VideoTransitionTrackItem ObjectID="d"><TransitionTrackItem><TrackItem><Start>{one}</Start><End>{three}</End></TrackItem><DisplayName>Dip to Black</DisplayName></TransitionTrackItem></VideoTransitionTrackItem>
<VideoComponentChain ObjectID="chain"><Components><Component ObjectRef="fx"/></Components></VideoComponentChain>
{component}{extra}</PremiereData>"#,
        one = filmcraft_time::TICKS_PER_SECOND,
        two = 2 * filmcraft_time::TICKS_PER_SECOND,
        three = 3 * filmcraft_time::TICKS_PER_SECOND,
        four = 4 * filmcraft_time::TICKS_PER_SECOND
    )
}

#[test]
fn transitions_are_not_media_and_shared_references_make_one_real_transition() {
    let (p, _, _) = import(fixture("", "").as_bytes(), &ImportOptions::default(), None).unwrap();
    let t = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0];
    assert_eq!(t.items.len(), 2);
    assert_eq!(t.transitions.len(), 1);
    let d = &t.transitions[0];
    assert_eq!(d.effect.effect, "dip_to_black");
    assert_eq!(d.start, Tick(filmcraft_time::TICKS_PER_SECOND));
    assert_eq!(d.duration, Tick(2 * filmcraft_time::TICKS_PER_SECOND));
    assert_eq!(d.from, Some(t.items[0].id));
    assert_eq!(d.to, Some(t.items[1].id));
}

fn lumetri(saturation: &str) -> String {
    fixture(
        r#"<VideoFilterComponent ObjectID="fx"><MatchName>AE.ADBE Lumetri</MatchName><Component><DisplayName>Localized Color</DisplayName><Params><Param ObjectRef="sat"/><Param ObjectRef="creative"/><Param ObjectRef="exposure"/></Params></Component></VideoFilterComponent>"#,
        &format!(
            r#"<VideoComponentParam ObjectID="sat"><ParameterID>20</ParameterID><Name>Duplicated label</Name><StartKeyframe>-100,{saturation},0,0</StartKeyframe></VideoComponentParam>
<VideoComponentParam ObjectID="creative"><ParameterID>31</ParameterID><Name>Duplicated label</Name><StartKeyframe>-100,115,0,0</StartKeyframe></VideoComponentParam>
<VideoComponentParam ObjectID="exposure"><ParameterID>11</ParameterID><StartKeyframe>-100,0.7,0,0</StartKeyframe></VideoComponentParam>"#
        ),
    )
}

#[test]
fn lumetri_uses_stable_ids_without_requiring_optional_control_type() {
    let (p, _, _) = import(lumetri("82").as_bytes(), &ImportOptions::default(), None).unwrap();
    let c = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items[0];
    let e = c.effect("lumetri").expect("color effect imported");
    assert_eq!(e.param("saturation").unwrap().value, ParamValue::Float(82.0));
    assert_eq!(e.param("creative_sat").unwrap().value, ParamValue::Float(115.0));
    assert_eq!(e.param("exposure").unwrap().value, ParamValue::Float(0.7));
}

#[test]
fn shape_components_create_native_graphics_instead_of_missing_files() {
    let xml = fixture(
        r#"<VideoFilterComponent ObjectID="fx"><MatchName>AE.ADBE Shape</MatchName><Component><DisplayName>Localized Shape</DisplayName></Component></VideoFilterComponent>"#,
        "",
    );
    let (p, _, report) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
    let c = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items[0];
    assert!(matches!(p.project.item(c.item).unwrap().kind, ItemKind::Graphic { .. }));
    assert!(!report.entries.iter().any(|e| e.message.contains("media unresolved")));
}

#[test]
fn hostile_colors_and_keyframe_lists_return_errors_without_panicking() {
    for raw in ["NaN", "inf", "-inf", "1e999", "garbage"] {
        let xml = lumetri(raw);
        let result = std::panic::catch_unwind(|| import(xml.as_bytes(), &ImportOptions::default(), None));
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }
    for keys in ["-1,1;".to_string(), "9223372036854775808,1;".into(), "1,NaN;".into(), "1,1;1,2;".into(), "1,1;".repeat(10001)] {
        let xml = lumetri("80").replace("<Name>Duplicated label</Name>", &format!("<Keyframes>{keys}</Keyframes>"));
        let result = std::panic::catch_unwind(|| import(xml.as_bytes(), &ImportOptions::default(), None));
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }
}

#[test]
fn leading_transitions_are_cropped_at_zero_and_color_keys_use_source_ticks() {
    let xml = lumetri("80")
        .replace("<Start>254016000000</Start><End>762048000000</End>", "<Start>-254016000000</Start><End>762048000000</End>")
        .replace("<ParameterID>20</ParameterID>", "<ParameterID>20</ParameterID><Keyframes>508032000000,80;254016000000,70;</Keyframes>");
    let (p, _, _) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
    let t = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0];
    assert_eq!(t.transitions[0].start, Tick::ZERO);
    assert_eq!(t.transitions[0].duration, Tick(3 * filmcraft_time::TICKS_PER_SECOND));
    let keys = &t.items[0].effect("lumetri").unwrap().param("saturation").unwrap().keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].time, Tick(filmcraft_time::TICKS_PER_SECOND));
}

#[test]
fn old_picture_provenance_defaults_remain_readable() {
    let (_, doc, _) = import(lumetri("80").as_bytes(), &ImportOptions::default(), None).unwrap();
    let mut json = serde_json::to_value(doc).unwrap();
    for seq in json["sequences"].as_array_mut().unwrap() {
        for track in seq["tracks"].as_array_mut().unwrap() {
            for item in track["items"].as_array_mut().unwrap() {
                item.as_object_mut().unwrap().remove("video_effects");
                item.as_object_mut().unwrap().remove("graphic");
                item.as_object_mut().unwrap().remove("motion_keys");
                for tr in item["transitions"].as_array_mut().unwrap() {
                    for key in ["object_id", "start", "end"] {
                        tr.as_object_mut().unwrap().remove(key);
                    }
                }
            }
        }
    }
    let old: Document = serde_json::from_value(json).unwrap();
    assert!(old.sequences[0].tracks[0].items[0].video_effects.is_empty());
    assert!(!old.sequences[0].tracks[0].items[0].graphic);
}

fn animated_motion(keys: &str) -> String {
    fixture(
        r#"<VideoFilterComponent ObjectID="fx"><MatchName>AE.ADBE Motion</MatchName><Component><Params><Param ObjectRef="position"/><Param ObjectRef="scale"/></Params></Component></VideoFilterComponent>"#,
        &format!(
            r#"<VideoComponentParam ObjectID="position"><ParameterID>1</ParameterID><IsTimeVarying>true</IsTimeVarying><StartKeyframe>-100,0.5:0.5,0,0</StartKeyframe><Keyframes>{keys}</Keyframes></VideoComponentParam>
<VideoComponentParam ObjectID="scale"><ParameterID>2</ParameterID><IsTimeVarying>true</IsTimeVarying><StartKeyframe>-100,100,0,0</StartKeyframe><DiscontinuousInterpolate>true</DiscontinuousInterpolate><Keyframes>0,100;254016000000,50;</Keyframes></VideoComponentParam>"#
        ),
    )
}

#[test]
fn animated_motion_retains_source_times_points_and_hold_segments() {
    let xml = animated_motion("254016000000,0.25:0.75;0,0.5:0.5;").replace("<InPoint>0</InPoint>", "<InPoint>127008000000</InPoint>");
    let (p, _, _) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
    let seq = p.project.sequence(p.sequences[0]).unwrap();
    let clip = &seq.video_tracks[0].items[0];
    let time = clip.effect_time_at(clip.start);
    assert_eq!(time, Tick(127008000000));
    let motion = clip.effect("motion").unwrap();
    let position = motion.param("position").unwrap();
    assert_eq!(position.keyframes[1].time, Tick(254016000000));
    assert_eq!(position.vec2_at(time), Vec2::new(f64::from(seq.settings.width) * 0.375, f64::from(seq.settings.height) * 0.625));
    let scale = motion.param("scale").unwrap();
    assert_eq!(scale.f64_at(time), 100.0);
    assert_eq!(scale.f64_at(Tick(254016000000)), 50.0);
}

#[test]
fn malformed_motion_keys_return_errors_without_panicking() {
    for keys in ["0,NaN:0;".to_string(), "0,0:inf;".into(), "-1,0:0;".into(), "9223372036854775808,0:0;".into(), "0,0:0;0,1:1;".into(), "0,0:0;".repeat(10001)]
    {
        let xml = animated_motion(&keys);
        let result = std::panic::catch_unwind(|| import(xml.as_bytes(), &ImportOptions::default(), None));
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }
}

#[test]
fn plugin_blur_is_identified_and_not_silently_substituted() {
    let xml = fixture(
        r#"<VideoFilterComponent ObjectID="fx"><MatchName>AE.Impact_Blur_FX</MatchName><Component><DisplayName>Gaussian Blur</DisplayName></Component></VideoFilterComponent>"#,
        "",
    );
    let (p, _, report) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
    let clip = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items[0];
    assert!(clip.effect("gaussian_blur").is_none());
    assert!(report.entries.iter().any(|e| e.message.contains("AE.Impact_Blur_FX") && e.message.contains("Gaussian Blur")));
}

#[test]
fn a_color_component_no_imported_clip_reaches_is_reported_not_dropped_silently() {
    let unattached = "not on an imported timeline clip";
    let clips = |p: &Imported| p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items.clone();
    let (p, _, report) = import(lumetri("80").as_bytes(), &ImportOptions::default(), None).unwrap();
    assert!(clips(&p).iter().any(|c| c.effect("lumetri").is_some()), "the attached grade imports");
    assert!(!report.mentions(unattached), "{report:?}");
    // The same component, no longer in any clip's chain; then also indexed only by ObjectUID.
    let detached = lumetri("80").replace(r#"<Component ObjectRef="fx"/>"#, "");
    let uid_only = detached.replace(r#"<VideoFilterComponent ObjectID="fx">"#, r#"<VideoFilterComponent ObjectUID="fx">"#);
    for xml in [detached, uid_only] {
        let (p, _, report) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
        let kept = clips(&p);
        assert!(!kept.is_empty() && kept.iter().all(|c| c.effect("lumetri").is_none()));
        assert_eq!(report.entries.iter().filter(|e| e.message.contains(unattached)).count(), 1, "{report:?}");
    }
    // Still in the chain, but of a reverse-speed clip the import skips: the grade is lost.
    let skipped = lumetri("80").replace(r#"<VideoClip ObjectID="ca">"#, r#"<VideoClip ObjectID="ca"><PlaybackSpeed>-1</PlaybackSpeed>"#);
    let (p, _, report) = import(skipped.as_bytes(), &ImportOptions::default(), None).unwrap();
    assert_eq!(clips(&p).len(), 1, "{report:?}");
    assert!(report.mentions("clip skipped"), "{report:?}");
    assert_eq!(report.entries.iter().filter(|e| e.message.contains(unattached)).count(), 1, "{report:?}");
}

/// A clip's Opacity component. Hand-written: the names stand for text in the user's language, and
/// ParameterID 2 for a second numbering the importer does not read.
fn opacity(percent: &str, mode: &str, extra: &str) -> String {
    fixture(
        r#"<VideoFilterComponent ObjectID="fx"><MatchName>AE.ADBE Opacity</MatchName><Component><DisplayName>Localized</DisplayName><Params><Param ObjectRef="o1"/><Param ObjectRef="o2"/><Param ObjectRef="o3"/></Params></Component></VideoFilterComponent>"#,
        &format!(
            r#"<VideoComponentParam ObjectID="o1"><ParameterID>1</ParameterID><Name>Label</Name>{extra}<StartKeyframe>-100,{percent},0,0</StartKeyframe></VideoComponentParam>
<VideoComponentParam ObjectID="o2"><ParameterID>2</ParameterID><Name>Label</Name><StartKeyframe>-100,22,0,0</StartKeyframe></VideoComponentParam>
<VideoComponentParam ObjectID="o3"><ParameterID>3</ParameterID><Name>Label</Name><StartKeyframe>-100,{mode},0,0</StartKeyframe></VideoComponentParam>"#
        ),
    )
}

#[test]
fn a_clip_keeps_its_opacity_and_mapped_blend_mode() {
    let (p, tree, report) = import(opacity("62", "10", "").as_bytes(), &ImportOptions::default(), None).unwrap();
    assert_eq!((tree.sequences[0].tracks[0].items[0].opacity, tree.sequences[0].tracks[0].items[0].blend_mode), (Some(62.0), Some(10)));
    let items = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items;
    let e = items[0].effect("opacity").expect("the clip's opacity effect");
    assert_eq!(e.param("opacity").unwrap().value, ParamValue::Float(62.0));
    let screen = filmcraft_project::effect::BLEND_MODES.iter().position(|m| *m == "Screen").unwrap() as u32;
    assert_eq!(e.param("blend").unwrap().value, ParamValue::Choice(screen));
    // The clip without the component is untouched, and nothing is reported as lost.
    assert!(items[1].effect("opacity").is_none_or(|e| e.param("blend").is_none_or(|b| b.value == ParamValue::Choice(0))));
    assert!(!report.entries.iter().any(|e| e.message.contains("Opacity") || e.message.contains("Localized") || e.message.contains("blend")), "{report:?}");
}

#[test]
fn an_opacity_flagged_time_varying_without_keyframes_is_read_as_static() {
    for extra in ["<IsTimeVarying>true</IsTimeVarying>", "<IsTimeVarying>true</IsTimeVarying><Keyframes></Keyframes>"] {
        let (p, _, report) = import(opacity("62", "10", extra).as_bytes(), &ImportOptions::default(), None).unwrap();
        let clip = &p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items[0];
        assert_eq!(clip.effect("opacity").unwrap().param("opacity").unwrap().value, ParamValue::Float(62.0), "{extra}");
        assert!(!report.mentions("animated"), "{extra}: {report:?}");
    }
}

#[test]
fn an_unmapped_blend_number_and_animated_or_out_of_range_opacity_are_reported_not_guessed() {
    let default = |xml: String, said: &str| {
        let (p, _, report) = import(xml.as_bytes(), &ImportOptions::default(), None).unwrap();
        assert!(report.mentions(said), "{said}: {report:?}");
        let clip = p.project.sequence(p.sequences[0]).unwrap().video_tracks[0].items[0].clone();
        let value = |param: &str| clip.effect("opacity").and_then(|e| e.param(param)).map(|p| p.value.clone());
        (value("opacity"), value("blend"))
    };
    let (full, normal) = (Some(ParamValue::Float(100.0)), Some(ParamValue::Choice(0)));
    // The opacity still applies beside a number with no mapping.
    let (percent, blend) = default(opacity("62", "19", ""), "blend mode number 19 is not mapped");
    assert_eq!(percent, Some(ParamValue::Float(62.0)));
    assert!(blend.is_none() || blend == normal);
    let keyed = "<IsTimeVarying>true</IsTimeVarying><Keyframes>0,62;254016000000,10;</Keyframes>";
    let (percent, _) = default(opacity("62", "0", keyed), "animated Opacity is not imported");
    assert!(percent.is_none() || percent == full);
    for bad in ["250", "-1", "NaN", "half"] {
        let (percent, _) = default(opacity(bad, "0", ""), "Opacity");
        assert!(percent.is_none() || percent == full, "{bad}");
    }
}
