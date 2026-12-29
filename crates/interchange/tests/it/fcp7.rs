//! Final Cut Pro 7 XML (xmeml): a hand-written Premiere-style document (written from the public
//! xmeml element descriptions) and export → import round trips.

use crate::support;

use filmcraft_interchange::{ExportOptions, Format, Imported, detect, export, import};
use filmcraft_media::Generator;
use filmcraft_project::{ItemKind, Keyframe, Label, Marker, MarkerId, MarkerKind, MediaRef, Param, ParamValue, Project, Sequence, TrackKind, TransitionAlign};
use filmcraft_time::{FrameRate, Tick};
use proptest::prelude::*;
use support::*;

const RATE: &str = "<rate><timebase>24</timebase><ntsc>TRUE</ntsc></rate>";

fn premiere_style_doc() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4">
  <project>
    <name>Lighthouse</name>
    <children>
      <bin>
        <name>Footage</name>
        <children>
          <clip id="masterclip-1">
            <name>tower.mov</name>
            <duration>2400</duration>
            {RATE}
            <labels><label2>Mango</label2></labels>
            <media><video><track><clipitem id="clipitem-m1"><name>tower.mov</name>
              <file id="file-1">
                <name>tower.mov</name>
                <pathurl>file://localhost/Volumes/Shoot/tower%20wide.mov</pathurl>
                {RATE}
                <duration>2400</duration>
                <timecode>{RATE}<string>01:00:00:00</string><frame>86400</frame><displayformat>NDF</displayformat></timecode>
                <media>
                  <video><samplecharacteristics>{RATE}<width>3840</width><height>2160</height></samplecharacteristics></video>
                  <audio><samplecharacteristics><depth>24</depth><samplerate>48000</samplerate></samplecharacteristics><channelcount>2</channelcount></audio>
                </media>
              </file>
            </clipitem></track></video></media>
          </clip>
        </children>
      </bin>
      <sequence id="sequence-1">
        <name>Main Edit</name>
        <duration>130</duration>
        {RATE}
        <timecode>{RATE}<string>01:00:00:00</string><frame>86400</frame><displayformat>NDF</displayformat></timecode>
        <media>
          <video>
            <format><samplecharacteristics>{RATE}<width>1920</width><height>1080</height><pixelaspectratio>square</pixelaspectratio></samplecharacteristics></format>
            <track>
              <clipitem id="clipitem-1">
                <masterclipid>masterclip-1</masterclipid>
                <name>tower.mov</name>
                <enabled>TRUE</enabled>
                {RATE}
                <start>0</start><end>-1</end><in>0</in><out>48</out>
                <file id="file-1"/>
                <link><linkclipref>clipitem-1</linkclipref><mediatype>video</mediatype><trackindex>1</trackindex><clipindex>1</clipindex></link>
                <link><linkclipref>clipitem-3</linkclipref><mediatype>audio</mediatype><trackindex>1</trackindex><clipindex>1</clipindex></link>
                <labels><label2>Cerulean</label2></labels>
              </clipitem>
              <transitionitem>
                {RATE}
                <start>36</start><end>60</end><alignment>center</alignment>
                <effect><name>Cross Dissolve</name><effectid>Cross Dissolve</effectid><effectcategory>Dissolve</effectcategory><effecttype>transition</effecttype><mediatype>video</mediatype></effect>
              </transitionitem>
              <clipitem id="clipitem-2">
                <name>waves</name>
                {RATE}
                <start>-1</start><end>120</end><in>100</in><out>172</out>
                <file id="file-2">
                  <name>waves.mov</name>
                  <pathurl>media/waves.mov</pathurl>
                  {RATE}
                  <duration>1000</duration>
                  <media><video><samplecharacteristics><width>1920</width><height>1080</height></samplecharacteristics></video></media>
                </file>
                <filter><effect>
                  <name>Basic Motion</name><effectid>basic</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype>
                  <parameter><parameterid>scale</parameterid><name>Scale</name><valuemin>0</valuemin><valuemax>1000</valuemax><value>100</value>
                    <keyframe><when>100</when><value>100</value></keyframe>
                    <keyframe><when>160</when><value>150</value></keyframe>
                  </parameter>
                  <parameter><parameterid>rotation</parameterid><name>Rotation</name><value>-12.5</value></parameter>
                  <parameter><parameterid>center</parameterid><name>Center</name><value><horiz>0.25</horiz><vert>-0.1</vert></value></parameter>
                </effect></filter>
                <filter><effect>
                  <name>Opacity</name><effectid>opacity</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype>
                  <parameter><parameterid>opacity</parameterid><name>opacity</name><valuemin>0</valuemin><valuemax>100</valuemax><value>50</value></parameter>
                </effect></filter>
                <filter><effect>
                  <name>Gaussian Blur</name><effectid>GaussianBlur</effectid><effecttype>filter</effecttype><mediatype>video</mediatype>
                </effect></filter>
                <filter><effect>
                  <name>Mystery Glow Pro</name><effectid>mystery</effectid><effecttype>filter</effecttype><mediatype>video</mediatype>
                </effect></filter>
                <marker><name>wave peak</name><comment>use this</comment><in>130</in><out>-1</out></marker>
              </clipitem>
            </track>
            <track>
              <clipitem id="clipitem-4">
                <name>Titles Nest</name>
                {RATE}
                <start>24</start><end>72</end><in>0</in><out>48</out>
                <sequence id="sequence-2"/>
              </clipitem>
              <generatoritem id="clipitem-7">
                <name>Red Matte</name>
                {RATE}
                <start>100</start><end>130</end><in>0</in><out>30</out>
                <effect><name>Color</name><effectid>Color</effectid><effectcategory>Matte</effectcategory><effecttype>generator</effecttype><mediatype>video</mediatype>
                  <parameter><parameterid>fillcolor</parameterid><name>Color</name><value><alpha>255</alpha><red>255</red><green>0</green><blue>0</blue></value></parameter>
                </effect>
              </generatoritem>
              <enabled>TRUE</enabled>
              <locked>TRUE</locked>
            </track>
          </video>
          <audio>
            <track>
              <clipitem id="clipitem-3">
                <name>tower.mov</name>
                {RATE}
                <start>0</start><end>48</end><in>0</in><out>48</out>
                <file id="file-1"/>
                <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>
                <filter><effect>
                  <name>Audio Levels</name><effectid>audiolevels</effectid><effectcategory>audiolevels</effectcategory><effecttype>audiolevels</effecttype><mediatype>audio</mediatype>
                  <parameter><parameterid>level</parameterid><name>Level</name><valuemin>0</valuemin><valuemax>3.98109</valuemax><value>0.5</value>
                    <keyframe><when>0</when><value>1</value></keyframe>
                    <keyframe><when>24</when><value>0.5</value></keyframe>
                  </parameter>
                </effect></filter>
                <link><linkclipref>clipitem-1</linkclipref><mediatype>video</mediatype></link>
                <link><linkclipref>clipitem-3</linkclipref><mediatype>audio</mediatype></link>
              </clipitem>
            </track>
            <track>
              <clipitem id="clipitem-5">
                <name>music.wav</name>
                <enabled>FALSE</enabled>
                {RATE}
                <start>0</start><end>120</end><in>0</in><out>120</out>
                <file id="file-3"><name>music.wav</name><pathurl>file:///Volumes/Audio/music.wav</pathurl>
                  <media><audio><samplecharacteristics><samplerate>44100</samplerate></samplecharacteristics><channelcount>2</channelcount></audio></media>
                </file>
              </clipitem>
            </track>
          </audio>
        </media>
        <marker><name>Check sky</name><comment></comment><in>30</in><out>-1</out></marker>
      </sequence>
      <sequence id="sequence-2">
        <name>Titles Nest</name>
        {RATE}
        <media>
          <video>
            <track>
              <clipitem id="clipitem-6">
                <name>waves fast</name>
                {RATE}
                <start>0</start><end>48</end><in>0</in><out>96</out>
                <file id="file-2"/>
                <filter><effect><name>Time Remap</name><effectid>timeremap</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype>
                  <parameter><parameterid>speed</parameterid><name>speed</name><value>200</value></parameter>
                  <parameter><parameterid>reverse</parameterid><name>reverse</name><value>FALSE</value></parameter>
                </effect></filter>
              </clipitem>
            </track>
          </video>
        </media>
      </sequence>
    </children>
  </project>
</xmeml>
"#
    )
}

#[test]
fn golden_premiere_style_nested_and_transitions() {
    let doc = premiere_style_doc();
    assert_eq!(detect(doc.as_bytes(), Some("xml")), Some(Format::Fcp7Xml));
    let (imp, rep) = import(doc.as_bytes(), Format::Fcp7Xml, Some("/proj")).unwrap();
    let p = &imp.project;
    assert_eq!(p.name, "Lighthouse");
    assert_eq!(imp.sequences.len(), 2);
    let main = imp.sequences.iter().copied().find(|s| p.item(*s).unwrap().name == "Main Edit").unwrap();
    let nest = imp.sequences.iter().copied().find(|s| p.item(*s).unwrap().name == "Titles Nest").unwrap();
    let s = p.sequence(main).unwrap();
    let r = FrameRate::FPS_23_976;
    assert_eq!(s.settings.frame_rate, r);
    assert_eq!(s.start_timecode, 86_400);

    assert_master_clip(p, r);
    assert_main_video_and_effects(p, s, r, &rep);
    assert_nested_and_audio(p, s, r, nest);
}

fn assert_master_clip(p: &Project, r: FrameRate) {
    // Master clip in the Footage bin, with its file characteristics.
    let tower = p.items.values().find(|i| i.name == "tower.mov").unwrap();
    let tm = tower.as_media().unwrap();
    assert_eq!(tm.media, MediaRef::File { path: "/Volumes/Shoot/tower wide.mov".into() });
    assert_eq!(tm.info.video.as_ref().unwrap().width, 3840);
    assert_eq!(tm.info.start_timecode, Some(86_400));
    assert_eq!(tm.info.duration, r.tick_of(2400));
    assert_eq!(tower.label, Label::Mango);
    let bin = p.root.children.iter().find_map(|c| if let filmcraft_project::BinEntry::Bin(b) = c { Some(b) } else { None }).unwrap();
    assert_eq!(bin.name, "Footage");
    assert_eq!(p.root.parent_of(tower.id), Some(bin.id));
}

fn assert_main_video_and_effects(p: &Project, s: &Sequence, r: FrameRate, rep: &filmcraft_interchange::Report) {
    // The centred dissolve defines both -1 edges at its cut (frame 48).
    let v1 = &s.video_tracks[0];
    assert_eq!(v1.items.len(), 2);
    let (c1, c2) = (&v1.items[0], &v1.items[1]);
    assert_eq!((c1.start, c1.duration), (r.tick_of(0), r.tick_of(48)));
    assert_eq!((c2.start, c2.duration, c2.source_in), (r.tick_of(48), r.tick_of(72), r.tick_of(112)));
    assert_eq!(c1.label, Label::Cerulean);
    assert_eq!(media_key(p, c2.item), "/proj/media/waves.mov");
    let t = &v1.transitions[0];
    assert_eq!((t.start, t.duration, t.from, t.to, t.align), (r.tick_of(36), r.tick_of(24), Some(c1.id), Some(c2.id), TransitionAlign::CenterAtCut));
    assert_eq!(t.effect.effect, "cross_dissolve");
    // The incoming clip's XML in-point is frame 100 at the start of the dissolve.
    // The 12 frames before the cut play at normal speed (#1687).
    assert_eq!(c2.source_time_at(t.start), r.tick_of(100));
    assert_eq!(c2.source_time_at(c2.start), r.tick_of(112));
    // Motion / opacity / generic effect by name.
    let scale = c2.effect("motion").unwrap().param("scale").unwrap();
    assert_eq!(scale.keyframes.len(), 2);
    assert_eq!(scale.keyframes[1].time, r.tick_of(160));
    assert_eq!(scale.keyframes[1].value, ParamValue::Float(150.0));
    assert_eq!(c2.effect("motion").unwrap().param("rotation").unwrap().value, ParamValue::Float(-12.5));
    let pos = c2.effect("motion").unwrap().param("position").unwrap().value.as_vec2().unwrap();
    assert!((pos.x - (960.0 + 480.0)).abs() < 1e-9 && (pos.y - (540.0 - 108.0)).abs() < 1e-9, "{pos:?}");
    assert_eq!(c2.effect("opacity").unwrap().param("opacity").unwrap().value, ParamValue::Float(50.0));
    assert!(c2.effect("gaussian_blur").is_some());
    assert!(rep.mentions("Mystery Glow Pro"), "{rep}");
    assert_eq!(c2.markers.len(), 1);
    assert_eq!((c2.markers[0].name.as_str(), c2.markers[0].start), ("wave peak", r.tick_of(130)));
}

fn assert_nested_and_audio(p: &Project, s: &Sequence, r: FrameRate, nest: filmcraft_project::ItemId) {
    // V2: nested sequence clip, colour matte generator, locked track.
    let v2 = &s.video_tracks[1];
    assert!(v2.locked);
    assert_eq!(v2.items[0].item, nest);
    assert!(matches!(p.item(v2.items[0].item).unwrap().kind, ItemKind::Sequence(_)));
    let g = p.item(v2.items[1].item).unwrap().as_media().unwrap();
    assert_eq!(g.media, MediaRef::Generator(Generator::ColorMatte { color: [1.0, 0.0, 0.0, 1.0] }));
    let ns = p.sequence(nest).unwrap();
    assert_eq!(ns.video_tracks[0].items[0].speed, 2.0);
    assert_eq!(ns.video_tracks[0].items[0].item, s.video_tracks[0].items[1].item, "file-2 reference shared across sequences");

    // Audio: levels as dB with keyframes, link to the video clip, disabled music.
    let a1 = &s.audio_tracks[0].items[0];
    let lvl = a1.effect("volume").unwrap().param("level").unwrap();
    assert!((lvl.keyframes[1].value.as_f64().unwrap() + 6.0206).abs() < 1e-3);
    assert_eq!(lvl.keyframes[0].value, ParamValue::Float(0.0));
    assert!(a1.link.is_some());
    assert_eq!(a1.link, s.video_tracks[0].items[0].link);
    let music = &s.audio_tracks[1].items[0];
    assert!(!music.enabled);
    assert!(p.item(music.item).unwrap().as_media().unwrap().info.video.is_none());
    assert_eq!(s.markers[0].name, "Check sky");
    assert_eq!(s.markers[0].start, r.tick_of(30));
}

fn rich_project() -> (Project, filmcraft_project::ItemId) {
    let r = FrameRate::FPS_29_97;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a b.mov", true, true, r);
    let b = media(&mut p, "/m/b.mov", true, true, r);
    let m = media(&mut p, "/m/music.wav", false, true, r);
    let nest = sequence(&mut p, "Nested", r, true);
    clip(&mut p, nest, TrackKind::Video, 0, b, 0..90, 30);
    let s = sequence(&mut p, "Main", r, true);
    p.sequence_mut(s).unwrap().start_timecode = 107_892;
    let v1 = clip(&mut p, s, TrackKind::Video, 0, a, 0..60, 10);
    let a1 = clip(&mut p, s, TrackKind::Audio, 0, a, 0..60, 10);
    link(&mut p, s, &[v1, a1]);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, b, 60..60 + (45), 300);
    transition(&mut p, s, (TrackKind::Video, 0), "dip_to_black", (Some(v1), Some(v2)), 50..50 + (20), TransitionAlign::CenterAtCut);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v2), None), 90..90 + (15), TransitionAlign::EndAtCut);
    let n = clip(&mut p, s, TrackKind::Video, 1, nest, 20..20 + (40), 0);
    let mm = clip(&mut p, s, TrackKind::Audio, 1, m, 0..105, 0);
    transition(&mut p, s, (TrackKind::Audio, 1), "constant_power", (None, Some(mm)), 0..10, TransitionAlign::StartAtCut);
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, it) = q.find_item_mut(v2).unwrap();
        it.speed = 1.5;
        it.label = Label::Rose;
        let mut sc = Param::new(ParamValue::Float(100.0));
        sc.keyframes.push(Keyframe::new(r.tick_of(300), ParamValue::Float(100.0)));
        sc.keyframes.push(Keyframe::new(r.tick_of(330), ParamValue::Float(80.0)));
        it.effect_mut("motion").unwrap().params.insert("scale".into(), sc);
        it.effect_mut("opacity").unwrap().params.insert("opacity".into(), Param::new(ParamValue::Float(75.0)));
        it.effects.push(filmcraft_project::find_effect("gaussian_blur").unwrap().instance());
        it.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(900),
            start: r.tick_of(310),
            duration: r.tick_of(5),
            name: "hit".into(),
            comment: "c".into(),
            kind: MarkerKind::Comment,
            color: Label::Yellow,
        });
        let (_, ni) = q.find_item_mut(n).unwrap();
        ni.enabled = false;
        ni.reverse = true;
        let (_, ai) = q.find_item_mut(a1).unwrap();
        ai.effect_mut("volume").unwrap().params.insert("level".into(), Param::new(ParamValue::Float(-6.0)));
        q.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(901),
            start: r.tick_of(12),
            duration: Tick::ZERO,
            name: "seq m".into(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Blue,
        });
        q.video_tracks[1].locked = true;
    }
    (p, s)
}

#[test]
fn rich_roundtrip() {
    let (p, s) = rich_project();
    let (imp, text, rep) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
    assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"4\">"));
    assert!(text.contains("<pathurl>file://localhost/m/a%20b.mov</pathurl>"), "{text}");
    assert!(!rep.has_warnings(), "{rep}");
    let si = only_seq(&imp);
    let q = &imp.project;
    for kind in [TrackKind::Video, TrackKind::Audio] {
        assert_eq!(structure(q, si, kind), structure(&p, s, kind), "{text}");
    }
    assert_eq!(links(q, si), links(&p, s));
    let qs = q.sequence(si).unwrap();
    let ps = p.sequence(s).unwrap();
    assert_eq!(qs.start_timecode, ps.start_timecode);
    assert!(qs.settings.drop_frame);
    assert_eq!(
        qs.markers.iter().map(|m| (&m.name, m.start, m.color)).collect::<Vec<_>>(),
        ps.markers.iter().map(|m| (&m.name, m.start, m.color)).collect::<Vec<_>>()
    );
    assert!(qs.video_tracks[1].locked);
    let v2 = &qs.video_tracks[0].items[1];
    let pv2 = &ps.video_tracks[0].items[1];
    assert_eq!(v2.label, Label::Rose);
    assert_eq!(v2.effect("motion").unwrap().param("scale"), pv2.effect("motion").unwrap().param("scale"));
    assert_eq!(v2.effect("opacity").unwrap().param("opacity").unwrap().value, ParamValue::Float(75.0));
    assert!(v2.effect("gaussian_blur").is_some());
    assert_eq!(
        v2.markers.iter().map(|m| (&m.name, m.start, m.duration)).collect::<Vec<_>>(),
        pv2.markers.iter().map(|m| (&m.name, m.start, m.duration)).collect::<Vec<_>>()
    );
    let lvl = qs.audio_tracks[0].items[0].effect("volume").unwrap().param("level").unwrap().value.as_f64().unwrap();
    assert!((lvl + 6.0).abs() < 1e-9);
    // nested sequence survived as a sequence item with its own clip
    let nested = qs.video_tracks[1].items[0].item;
    assert_eq!(q.item(nested).unwrap().name, "Nested");
    assert_eq!(q.sequence(nested).unwrap().video_tracks[0].items[0].source_in, FrameRate::FPS_29_97.tick_of(30));
    // Re-export is stable.
    let (again, _) = export(q, si, Format::Fcp7Xml, &ExportOptions::default()).unwrap();
    let (imp2, _) = import(&again, Format::Fcp7Xml, None).unwrap();
    assert_eq!(structure(&imp2.project, imp2.sequences[0], TrackKind::Video), structure(&p, s, TrackKind::Video));
}

/// #1868: renaming the panel does not change an export. FCP7 XML and FCPXML keep writing the
/// effect name other applications read back, so a file exported today matches one exported before.
#[test]
fn grading_keeps_its_interchange_name() {
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
    it.effects.push(filmcraft_project::find_effect("lumetri").unwrap().instance());
    let (fcp7, _) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).unwrap();
    let fcp7 = String::from_utf8(fcp7).unwrap();
    assert!(fcp7.contains("<name>Lumetri Color</name>"), "{fcp7}");
    assert!(!fcp7.contains("Color Grading"), "{fcp7}");
    let (fcpxml, _) = export(&p, s, Format::Fcpxml, &ExportOptions::default()).unwrap();
    let fcpxml = String::from_utf8(fcpxml).unwrap();
    assert!(fcpxml.contains("name=\"Lumetri Color\""), "{fcpxml}");
    assert!(!fcpxml.contains("Color Grading"), "{fcpxml}");
    // the label the user sees is the current one
    assert_eq!(filmcraft_project::find_effect("lumetri").unwrap().name, "Color Grading");
}

/// #6495: FCP7 XML and FCPXML carry Color Grading's tone values, which the reference grades with
/// its own curves: a Color Grading read from them takes those curves (`reference_tone`), and
/// exporting one with the older curves (saved before, or from a built-in look) and a tone control
/// in use warns about the change. A new SDR instance, a disabled one, one whose section is
/// switched off and one whose tone controls are all 0 export without that warning.
#[test]
fn color_grading_tone_curves_through_xml() {
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let set_grade = |p: &mut Project, older: bool| {
        let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
        let mut e = filmcraft_project::find_effect("lumetri").unwrap().instance();
        if older {
            e.params.remove("reference_tone");
        }
        e.params.insert("exposure".into(), Param::new(ParamValue::Float(1.0)));
        it.effects.retain(|e| e.effect != "lumetri");
        it.effects.push(e);
    };
    let warns = |rep: &filmcraft_interchange::Report| rep.warnings().any(|w| w.message.contains("older tone curves"));
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        set_grade(&mut p, true);
        let (bytes, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
        assert!(warns(&rep), "{format:?}: an older grade exports silently: {rep}");
        let (imp, _) = import(&bytes, format, None).unwrap();
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let grade = q.video_tracks[0].items[0].effects.iter().find(|e| e.effect == "lumetri").expect("the grade comes back");
        assert_eq!(grade.param("reference_tone").and_then(|p| p.value.as_bool()), Some(true), "{format:?}: read without the reference's curves");
        for track in [false, true] {
            let mut muted = p.clone();
            let video = &mut muted.sequence_mut(s).unwrap().video_tracks[0];
            if track {
                video.enabled = false;
            } else {
                video.items[0].enabled = false;
            }
            let (_, rep) = export(&muted, s, format, &ExportOptions::default()).unwrap();
            assert!(!warns(&rep), "{format:?}: a disabled track or clip warns: {rep}");
        }
        set_grade(&mut p, false);
        let (_, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
        assert!(!warns(&rep), "{format:?}: a new grade warns: {rep}");
        // an older grade that renders the same under both curves doesn't warn
        let quiet: [(&str, &dyn Fn(&mut filmcraft_project::EffectInstance)); 3] = [
            ("disabled", &|e| e.enabled = false),
            ("Basic Correction off", &|e| e.params.get_mut("basic_on").unwrap().value = ParamValue::Bool(false)),
            ("tone controls at 0", &|e| e.params.get_mut("exposure").unwrap().value = ParamValue::Float(0.0)),
        ];
        for (what, change) in quiet {
            set_grade(&mut p, true);
            let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
            change(it.effects.iter_mut().find(|e| e.effect == "lumetri").unwrap());
            let (_, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
            assert!(!warns(&rep), "{format:?}: an older grade that is {what} warns: {rep}");
        }
    }
    // inside a nested sequence, the grade counts only where an enabled clip shows the sequence
    let (mut p, s) = rich_project();
    let placement = p.sequence(s).unwrap().video_tracks[1].items[0].clone();
    let inner = p.sequence(placement.item).unwrap().video_tracks[0].items[0].id;
    let mut grade = filmcraft_project::find_effect("lumetri").unwrap().instance();
    grade.params.remove("reference_tone");
    grade.params.insert("exposure".into(), Param::new(ParamValue::Float(1.0)));
    p.sequence_mut(placement.item).unwrap().find_item_mut(inner).unwrap().1.effects.push(grade);
    for enabled in [false, true] {
        p.sequence_mut(s).unwrap().find_item_mut(placement.id).unwrap().1.enabled = enabled;
        for format in [Format::Fcp7Xml, Format::Fcpxml] {
            let (_, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
            assert_eq!(warns(&rep), enabled, "{format:?}: nested placement enabled {enabled}: {rep}");
        }
    }
}

/// #6495: HDR uses the older curves even on new grades. XML imports them in SDR.
#[test]
fn xml_warns_for_new_tone_controls_in_their_own_hdr_sequence() {
    use filmcraft_color::WorkingSpace::{Rec709, Rec2100Hlg, Rec2100Pq};

    let (mut p, root) = rich_project();
    let placement = &mut p.sequence_mut(root).unwrap().video_tracks[1].items[0];
    placement.enabled = true;
    let nested = placement.item;
    let mut grade = filmcraft_project::find_effect("lumetri").unwrap().instance();
    grade.params.insert("exposure".into(), Param::new(ParamValue::Float(1.0)));
    p.sequence_mut(nested).unwrap().video_tracks[0].items[0].effects.push(grade);
    let warns = |rep: &filmcraft_interchange::Report| rep.warnings().any(|w| w.message.contains("older tone curves"));
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        for working in [Rec2100Pq, Rec2100Hlg] {
            p.sequence_mut(nested).unwrap().settings.color.working = working;
            let (bytes, rep) = export(&p, nested, format, &ExportOptions::default()).unwrap();
            assert!(warns(&rep), "{format:?} exported {working:?} silently");
            let (imp, _) = import(&bytes, format, None).unwrap();
            assert_eq!(imp.project.sequence(only_seq(&imp)).unwrap().settings.color.working, Rec709);
            p.sequence_mut(root).unwrap().settings.color.working = Rec709;
            let (_, rep) = export(&p, root, format, &ExportOptions::default()).unwrap();
            assert!(warns(&rep), "{format:?} missed nested {working:?}");
            p.sequence_mut(root).unwrap().settings.color.working = working;
            p.sequence_mut(nested).unwrap().settings.color.working = Rec709;
            let (_, rep) = export(&p, root, format, &ExportOptions::default()).unwrap();
            assert!(!warns(&rep), "{format:?} warned for an SDR grade in an HDR parent");
        }
    }
}

/// #6340: FCP7 XML and FCPXML hold the reference's Pan direction. A VR Projection saved before
/// FilmCraft took it (no `reference_sign` flag, Pan keyframed) and a new one both come back turned
/// the way they were. FCPXML carries static values only.
#[test]
fn vr_projection_pan_direction_survives_xml_round_trips() {
    let r = FrameRate::FPS_29_97;
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
    let mut old = filmcraft_project::find_effect("vr_projection").unwrap().instance();
    old.params.remove("reference_sign");
    let mut pan = Param::new(ParamValue::Float(30.0));
    pan.keyframes = vec![Keyframe::new(r.tick_of(10), ParamValue::Float(0.0)), Keyframe::new(r.tick_of(40), ParamValue::Float(90.0))];
    old.params.insert("pan".into(), pan);
    let mut new = filmcraft_project::find_effect("vr_projection").unwrap().instance();
    new.params.insert("pan".into(), Param::new(ParamValue::Float(60.0)));
    it.effects.extend([old, new]);
    let before: Vec<_> = it.effects.iter().filter(|e| e.effect == "vr_projection").cloned().collect();
    // the Pan an instance shows at media time `t`, in the reference's direction
    let shown = |e: &filmcraft_project::EffectInstance, t: Tick, keyed: bool| {
        let pan = if keyed { e.f64_at("pan", t) } else { e.param("pan").unwrap().value.as_f64().unwrap() };
        if e.param("reference_sign").and_then(|p| p.value.as_bool()) == Some(true) { pan } else { -pan }
    };
    for (format, keyed) in [(Format::Fcp7Xml, true), (Format::Fcpxml, false)] {
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let after: Vec<_> = q.video_tracks[0].items[0].effects.iter().filter(|e| e.effect == "vr_projection").collect();
        assert_eq!(after.len(), 2, "{format:?}: {text}");
        for (a, b) in before.iter().zip(after) {
            for f in [10, 25, 40] {
                let (a, b) = (shown(a, r.tick_of(f), keyed), shown(b, r.tick_of(f), keyed));
                assert!((a - b).abs() < 1e-6, "{format:?} frame {f}: {a} became {b}");
            }
        }
    }
}

/// #6510: FCP7 XML and FCPXML hold the reference's Curvature direction. A Lens Distortion saved before
/// FilmCraft took it (no `reference_sign` flag, Curvature keyframed) and a new one both come back turned
/// the way they were. FCPXML carries static values only.
#[test]
fn lens_distortion_curvature_direction_survives_xml_round_trips() {
    let r = FrameRate::FPS_29_97;
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
    let mut old = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
    old.params.remove("reference_sign");
    let mut curv = Param::new(ParamValue::Float(30.0));
    curv.keyframes = vec![Keyframe::new(r.tick_of(10), ParamValue::Float(0.0)), Keyframe::new(r.tick_of(40), ParamValue::Float(90.0))];
    old.params.insert("curvature".into(), curv);
    let mut new = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
    new.params.insert("curvature".into(), Param::new(ParamValue::Float(60.0)));
    it.effects.extend([old, new]);
    let before: Vec<_> = it.effects.iter().filter(|e| e.effect == "lens_distortion").cloned().collect();
    // the Curvature an instance shows at media time `t`, in the reference's direction
    let shown = |e: &filmcraft_project::EffectInstance, t: Tick, keyed: bool| {
        let v = if keyed { e.f64_at("curvature", t) } else { e.param("curvature").unwrap().value.as_f64().unwrap() };
        if e.param("reference_sign").and_then(|p| p.value.as_bool()) == Some(true) { v } else { -v }
    };
    for (format, keyed) in [(Format::Fcp7Xml, true), (Format::Fcpxml, false)] {
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let after: Vec<_> = q.video_tracks[0].items[0].effects.iter().filter(|e| e.effect == "lens_distortion").collect();
        assert_eq!(after.len(), 2, "{format:?}: {text}");
        // every instance read from the file carries the flag (the saved one with its values turned)
        let flagged = |e: &filmcraft_project::EffectInstance| e.param("reference_sign").and_then(|p| p.value.as_bool()) == Some(true);
        assert!(after.iter().all(|e| flagged(e)), "{format:?}: {text}");
        for (a, b) in before.iter().zip(after) {
            for f in [10, 25, 40] {
                let (a, b) = (shown(a, r.tick_of(f), keyed), shown(b, r.tick_of(f), keyed));
                assert!((a - b).abs() < 1e-6, "{format:?} frame {f}: {a} became {b}");
            }
        }
    }
}

/// #6510: the Fill controls of a new Lens Distortion come back from FCP7 XML as they were: Fill Alpha
/// off stays off (the corners stay transparent) and Fill Color keeps its colour. FCPXML cannot hold
/// them, so the export says so, and says nothing when both are as a new instance has them.
#[test]
fn lens_distortion_fill_survives_fcp7_and_fcpxml_says_it_cannot() {
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
    let mut off = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
    off.params.insert("fill_alpha".into(), Param::new(ParamValue::Bool(false)));
    off.params.insert("fill_color".into(), Param::new(ParamValue::Color([0.25, 0.5, 0.75, 1.0])));
    let on = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
    it.effects.extend([off, on.clone()]);
    let (imp, text, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    let after: Vec<_> = q.video_tracks[0].items[0].effects.iter().filter(|e| e.effect == "lens_distortion").collect();
    assert_eq!(after.len(), 2, "{text}");
    let alpha = |e: &filmcraft_project::EffectInstance| e.param("fill_alpha").and_then(|p| p.value.as_bool());
    assert_eq!((alpha(after[0]), alpha(after[1])), (Some(false), Some(true)), "{text}");
    let c = after[0].param("fill_color").and_then(|p| p.value.as_color()).unwrap_or_default();
    assert!(c.iter().zip([0.25, 0.5, 0.75, 1.0]).all(|(a, b)| (a - b).abs() < 0.01), "{c:?} in {text}");

    let (_, report) = export(&p, s, Format::Fcpxml, &ExportOptions::default()).expect("export");
    assert!(report.warnings().any(|w| w.message.contains("Fill Alpha")), "{:?}", report.warnings().collect::<Vec<_>>());
    let (mut q, s) = rich_project();
    let first = q.sequence(s).unwrap().video_tracks[0].items[0].id;
    q.sequence_mut(s).unwrap().find_item_mut(first).unwrap().1.effects.push(on);
    let (_, report) = export(&q, s, Format::Fcpxml, &ExportOptions::default()).expect("export");
    assert!(!report.warnings().any(|w| w.message.contains("Fill Alpha")), "default fill loses nothing");
}

/// #6510: an animated Fill Color is not silently lost. Its stored colour can be white while its keys turn red;
/// FCP7 XML writes no colour keys and FCPXML no colour at all, so both exports warn, and a static colour
/// (kept by FCP7) or a white one that never changes does not make FCP7 warn.
#[test]
fn animated_lens_distortion_fill_color_is_warned_about_in_both_formats() {
    let r = FrameRate::FPS_29_97;
    let lens = |keys: Option<[f32; 4]>, base: [f32; 4]| {
        let mut e = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
        let mut c = Param::new(ParamValue::Color(base));
        if let Some(k) = keys {
            c.keyframes = vec![Keyframe::new(r.tick_of(0), ParamValue::Color(k))];
        }
        e.params.insert("fill_color".into(), c);
        e
    };
    let count = |report: &filmcraft_interchange::Report| report.warnings().filter(|w| w.message.contains("Fill Color")).map(|w| w.count).sum::<u32>();
    let run = |e: filmcraft_project::EffectInstance, format| {
        let (mut p, s) = rich_project();
        let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(first).unwrap().1.effects.push(e);
        export(&p, s, format, &ExportOptions::default()).expect("export").1
    };
    let red = [1.0, 0.0, 0.0, 1.0];
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        assert_eq!(count(&run(lens(Some(red), [1.0; 4]), format)), 1, "{format:?}: animated to red from a white base");
        assert_eq!(count(&run(lens(Some([1.0; 4]), [1.0; 4]), format)), 0, "{format:?}: animated but always white");
    }
    assert_eq!(count(&run(lens(None, red), Format::Fcp7Xml)), 0, "a static colour survives FCP7");
    assert_eq!(count(&run(lens(None, red), Format::Fcpxml)), 1, "a static colour is lost in FCPXML");
}

/// #6510: a Lens Distortion saved before the reference model (no flag, no Fill fields) keeps its
/// transparent corners in an FCP7 XML round trip (it is written with Fill Alpha off) and both exports
/// warn that the picture differs, and (FCPXML) that Fill is lost, for every sequence the file writes:
/// the exported one and the nested one, not a sequence nothing uses.
#[test]
fn saved_lens_distortion_exports_say_what_they_lose() {
    let saved = || {
        let mut e = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
        for k in ["reference_sign", "fill_alpha", "fill_color"] {
            e.params.remove(k);
        }
        e.params.insert("curvature".into(), Param::new(ParamValue::Float(-50.0)));
        e
    };
    let r = FrameRate::FPS_29_97;
    let (mut p, s) = rich_project();
    let nested = p.items.values().find(|i| i.name == "Nested").unwrap().id;
    let a = p.items.values().find(|i| matches!(i.kind, ItemKind::Media(_))).unwrap().id;
    let unused = sequence(&mut p, "Unused", r, true);
    clip(&mut p, unused, TrackKind::Video, 0, a, 0..30, 0);
    for seq in [s, nested, unused] {
        let q = p.sequence_mut(seq).unwrap();
        q.video_tracks[0].items[0].effects.push(saved());
    }
    let count = |report: &filmcraft_interchange::Report, text: &str| report.warnings().filter(|w| w.message.contains(text)).map(|w| w.count).sum::<u32>();
    let (_, fcp7) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).expect("export");
    assert_eq!((count(&fcp7, "picture differs"), count(&fcp7, "Fill Alpha")), (2, 0));
    let (_, fcpxml) = export(&p, s, Format::Fcpxml, &ExportOptions::default()).expect("export");
    assert_eq!((count(&fcpxml, "picture differs"), count(&fcpxml, "Fill Alpha")), (2, 2));

    let (imp, text, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    let lens = q.video_tracks[0].items[0].effects.iter().find(|e| e.effect == "lens_distortion").expect("lens");
    assert_eq!(lens.param("fill_alpha").and_then(|p| p.value.as_bool()), Some(false), "corners stay transparent: {text}");
}

/// #6510: the XML writers export a nested child at any depth, so the Lens Distortion note follows
/// them: a saved lens `links` sequences below the exported one is named, whether that is 16 or 17.
#[test]
fn saved_lens_distortion_deep_in_a_nested_chain_warns() {
    for links in [16usize, 17, 20] {
        for format in [Format::Fcp7Xml, Format::Fcpxml] {
            let r = FrameRate::FPS_29_97;
            let mut p = Project::new("P");
            let a = media(&mut p, "/m/a.mov", true, true, r);
            let mut below = sequence(&mut p, "Leaf", r, true);
            let c = clip(&mut p, below, TrackKind::Video, 0, a, 0..30, 0);
            let mut e = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
            for k in ["reference_sign", "fill_alpha", "fill_color"] {
                e.params.remove(k);
            }
            e.params.insert("curvature".into(), Param::new(ParamValue::Float(-50.0)));
            p.sequence_mut(below).unwrap().find_item_mut(c).unwrap().1.effects.push(e);
            for level in (0..links).rev() {
                let parent = sequence(&mut p, &format!("L{level}"), r, true);
                clip(&mut p, parent, TrackKind::Video, 0, below, 0..30, 0);
                below = parent;
            }
            let (_, rep) = export(&p, below, format, &ExportOptions::default()).expect("export");
            let n: u32 = rep.warnings().filter(|w| w.message.contains("picture differs")).map(|w| w.count).sum();
            assert_eq!(n, 1, "{format:?} links {links}: {rep}");
        }
    }
}

/// #6331: FCP7 XML and FCPXML hold the reference's X and Y tilt. A 3D Rotate saved before
/// FilmCraft took it (no `reference_sign` flag, X Rotation keyframed) and a new one both come back
/// tilted the way they were. FCPXML carries static values only.
#[test]
fn rotate_3d_tilt_survives_xml_round_trips() {
    let r = FrameRate::FPS_29_97;
    let (mut p, s) = rich_project();
    let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
    let mut old = filmcraft_project::find_effect("rotate_3d").unwrap().instance();
    old.params.remove("reference_sign");
    let mut x = Param::new(ParamValue::Float(30.0));
    x.keyframes = vec![Keyframe::new(r.tick_of(10), ParamValue::Float(0.0)), Keyframe::new(r.tick_of(40), ParamValue::Float(45.0))];
    old.params.insert("rot_x".into(), x);
    old.params.insert("rot_y".into(), Param::new(ParamValue::Float(-20.0)));
    let mut new = filmcraft_project::find_effect("rotate_3d").unwrap().instance();
    new.params.insert("rot_x".into(), Param::new(ParamValue::Float(15.0)));
    new.params.insert("rot_y".into(), Param::new(ParamValue::Float(25.0)));
    it.effects.extend([old, new]);
    let before: Vec<_> = it.effects.iter().filter(|e| e.effect == "rotate_3d").cloned().collect();
    // the rotation an instance shows about `axis` at media time `t`, in the reference's direction
    let shown = |e: &filmcraft_project::EffectInstance, axis: &str, t: Tick, keyed: bool| {
        let v = if keyed { e.f64_at(axis, t) } else { e.param(axis).unwrap().value.as_f64().unwrap() };
        if e.param("reference_sign").and_then(|p| p.value.as_bool()) == Some(true) { v } else { -v }
    };
    for (format, keyed) in [(Format::Fcp7Xml, true), (Format::Fcpxml, false)] {
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let after: Vec<_> = q.video_tracks[0].items[0].effects.iter().filter(|e| e.effect == "rotate_3d").collect();
        assert_eq!(after.len(), 2, "{format:?}: {text}");
        for (a, b) in before.iter().zip(after) {
            for axis in ["rot_x", "rot_y"] {
                for f in [10, 25, 40] {
                    let (a, b) = (shown(a, axis, r.tick_of(f), keyed), shown(b, axis, r.tick_of(f), keyed));
                    assert!((a - b).abs() < 1e-6, "{format:?} {axis} frame {f}: {a} became {b}");
                }
            }
        }
    }
}

#[test]
fn version_5_and_generators() {
    let (mut p, s) = rich_project();
    let g = generator(&mut p, "Bars", Generator::BarsAndTone);
    let k = generator(&mut p, "Black", Generator::BlackVideo);
    clip(&mut p, s, TrackKind::Video, 2, g, 0..30, 0);
    clip(&mut p, s, TrackKind::Video, 2, k, 30..30 + (30), 0);
    let o = ExportOptions { xmeml_version: 5, ..Default::default() };
    let (imp, text, _) = roundtrip(&p, s, Format::Fcp7Xml, &o);
    assert!(text.contains("<xmeml version=\"5\">"));
    assert!(text.contains("<effectid>slug</effectid>"));
    let si = only_seq(&imp);
    assert_eq!(structure(&imp.project, si, TrackKind::Video), structure(&p, s, TrackKind::Video));
}

// ---------------------------------------------------------------------------------------------
// Property round trip over multi-track timelines with transitions, speed, links, enable flags.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct G {
    track: usize,
    gap: i64,
    dur: i64,
    media: usize,
    src: i64,
    speed: u8,
    enabled: bool,
    tr: u8,
    tr_len: i64,
    audio: bool,
}

fn gen_clip() -> impl Strategy<Value = G> {
    (0usize..3, 0i64..3, 20i64..150, 0usize..3, 0i64..2000, 0u8..5, prop::bool::weighted(0.9), 0u8..6, 1i64..9, any::<bool>()).prop_map(
        |(track, gap, dur, media, src, speed, enabled, tr, tr_len, audio)| G { track, gap: gap * 5, dur, media, src, speed, enabled, tr, tr_len, audio },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn xmeml_roundtrip(clips in prop::collection::vec(gen_clip(), 1..20), ri in 0usize..5) {
        let rate = [FrameRate::FPS_23_976, FrameRate::FPS_25, FrameRate::FPS_29_97, FrameRate::FPS_59_94, FrameRate::FPS_24][ri];
        let mut p = Project::new("P");
        let ms = [media(&mut p, "/x/one.mov", true, true, rate), media(&mut p, "/x/two.mov", true, true, rate), media(&mut p, "/y/three four.mxf", true, true, rate)];
        let s = sequence(&mut p, "S", rate, false);
        let mut ends = [0i64; 3];
        let mut prev: [Option<filmcraft_project::ClipId>; 3] = [None; 3];
        let mut aends = [0i64; 3];
        for g in &clips {
            let t = ends[g.track] + g.gap;
            let v = clip(&mut p, s, TrackKind::Video, g.track, ms[g.media], t..t + (g.dur), g.src);
            {
                let q = p.sequence_mut(s).unwrap();
                let (_, it) = q.find_item_mut(v).unwrap();
                it.enabled = g.enabled;
                match g.speed {
                    1 => it.speed = 2.0,
                    2 => it.speed = 0.5,
                    3 => it.reverse = true,
                    _ => {}
                }
            }
            let d = g.tr_len;
            let adjacent = g.gap == 0 && prev[g.track].is_some();
            match g.tr {
                0 if adjacent => transition(&mut p, s, (TrackKind::Video, g.track), "cross_dissolve", (prev[g.track], Some(v)), t - d / 2..t - d / 2 + (d), TransitionAlign::CenterAtCut),
                1 if adjacent => transition(&mut p, s, (TrackKind::Video, g.track), "dip_to_white", (prev[g.track], Some(v)), t..t + (d), TransitionAlign::StartAtCut),
                2 if adjacent => transition(&mut p, s, (TrackKind::Video, g.track), "push", (prev[g.track], Some(v)), t - d..t - d + (d), TransitionAlign::EndAtCut),
                3 if !adjacent => transition(&mut p, s, (TrackKind::Video, g.track), "cross_dissolve", (None, Some(v)), t..t + (d), TransitionAlign::StartAtCut),
                _ => {}
            }
            if g.audio && aends[g.track] <= t {
                let a = clip(&mut p, s, TrackKind::Audio, g.track, ms[g.media], t..t + (g.dur), g.src);
                link(&mut p, s, &[v, a]);
                aends[g.track] = t + g.dur;
            }
            ends[g.track] = t + g.dur;
            prev[g.track] = Some(v);
        }
        let (imp, text, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
        let si = only_seq(&imp);
        prop_assert_eq!(structure(&imp.project, si, TrackKind::Video), structure(&p, s, TrackKind::Video), "{}", text);
        prop_assert_eq!(structure(&imp.project, si, TrackKind::Audio), structure(&p, s, TrackKind::Audio));
        prop_assert_eq!(links(&imp.project, si), links(&p, s));
    }
}

#[test]
fn a_master_clip_used_by_an_earlier_sequence_still_lands_in_its_bin() {
    // Premiere and other writers may put a stringout sequence ahead of the bins that hold its clips.
    let file = format!(
        r#"<file id="file-1"><name>take.mov</name><pathurl>file://localhost/media/take.mov</pathurl>{RATE}<duration>120</duration><media><video><samplecharacteristics><width>1920</width><height>1080</height></samplecharacteristics></video></media></file>"#
    );
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4"><project><name>Order</name><children>
  <bin><name>Stringouts</name><children>
    <sequence id="sequence-1"><name>All takes</name><duration>120</duration>{RATE}
      <media><video><track><clipitem id="clipitem-1"><masterclipid>masterclip-1</masterclipid><name>take</name>{RATE}
        <start>0</start><end>120</end><in>0</in><out>120</out>{file}</clipitem></track></video></media>
    </sequence>
  </children></bin>
  <bin><name>Footage</name><children><bin><name>Comedy</name><children>
    <clip id="masterclip-1"><name>take</name><duration>120</duration>{RATE}
      <media><video><track><clipitem id="clipitem-2"><masterclipid>masterclip-1</masterclipid><name>take</name>{RATE}<file id="file-1"/></clipitem></track></video></media>
    </clip>
  </children></bin></children></bin>
</children></project></xmeml>"#
    );
    let (imp, _) = import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    let p = &imp.project;
    let mut items = Vec::new();
    p.root.all_items(&mut items);
    let take = items.iter().copied().find(|i| p.item(*i).unwrap().name == "take.mov").unwrap();
    assert_eq!(items.iter().filter(|i| **i == take).count(), 1);
    let bin = p.root.parent_of(take).unwrap();
    assert_ne!(bin, p.root.id, "the take was left loose at the top");
    assert_eq!(p.root.find_bin(bin).unwrap().name, "Comedy");
}

/// `start`/`end`/`in`/`out` of every sequence clip item in an exported document.
fn clip_spans(xml: &str) -> Vec<(i64, i64, i64, i64)> {
    let tag = |block: &str, name: &str| -> i64 {
        let open = format!("<{name}>");
        let at = block.find(&open).unwrap_or_else(|| panic!("no <{name}> in {block}")) + open.len();
        block[at..].split('<').next().unwrap().trim().parse().unwrap()
    };
    xml.split("<clipitem").skip(1).filter(|b| b.contains("<start>")).map(|b| (tag(b, "start"), tag(b, "end"), tag(b, "in"), tag(b, "out"))).collect()
}

/// #340: a clip placed by seconds in a 23.976 sequence has sub-frame start, duration and source in.
/// Its record span and source span were rounded to frames independently, so `out - in` could come
/// out a frame shorter than `end - start` (Premiere then reads a different source range).
#[test]
fn sub_frame_clips_keep_equal_source_and_record_spans() {
    const SECOND: i64 = 254_016_000_000;
    let r = FrameRate::FPS_23_976;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let s = sequence(&mut p, "t", r, false);
    let c = clip(&mut p, s, TrackKind::Video, 0, a, 0..24, 0);
    // the issue's case first (start 0, source in 20 s, 3 s long), then starts, ins and lengths in tenths of a second
    let mut cases = vec![(0, 200, 30)];
    for start in [0, 1, 5, 17, 33] {
        for src in [0, 3, 7, 200, 413] {
            for dur in [1, 4, 30, 71, 125] {
                cases.push((start, src, dur));
            }
        }
    }
    for (start, src, dur) in cases {
        let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(c).unwrap();
        it.start = Tick(start * SECOND / 10);
        it.source_in = Tick(src * SECOND / 10);
        it.duration = Tick(dur * SECOND / 10);
        let (bytes, _) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).expect("export");
        let xml = String::from_utf8(bytes).unwrap();
        let spans = clip_spans(&xml);
        assert_eq!(spans.len(), 1, "{xml}");
        let (start_f, end_f, in_f, out_f) = spans[0];
        assert_eq!(out_f - in_f, end_f - start_f, "start {start}, in {src}, duration {dur} (tenths of a second): {spans:?}");
    }
}

/// #463: a stereo file split onto two mono tracks (A1 = channel 1, A2 = channel 2) lost the right channel,
/// because every audio clip item was written with `sourcetrack/trackindex` 1 and the importer ignored it.
#[test]
fn split_mono_tracks_keep_their_source_channel() {
    let r = FrameRate::FPS_23_976;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.wav", false, true, r);
    let s = sequence(&mut p, "t", r, false);
    let left = clip(&mut p, s, TrackKind::Audio, 0, a, 0..24, 0);
    let right = clip(&mut p, s, TrackKind::Audio, 1, a, 0..24, 0);
    for (id, ch) in [(left, 0u16), (right, 1u16)] {
        let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(id).unwrap();
        it.source_channels = vec![ch];
    }
    let (imp, xml, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
    assert!(xml.contains("<trackindex>2</trackindex>"), "{xml}");
    let seq = imp.project.sequence(only_seq(&imp)).unwrap();
    let channels = |t: usize| seq.tracks(TrackKind::Audio)[t].items.iter().map(|i| i.source_channels.clone()).collect::<Vec<_>>();
    assert_eq!(channels(0), vec![vec![0u16]], "{xml}");
    assert_eq!(channels(1), vec![vec![1u16]], "{xml}");
    let (bytes, _) = export(&imp.project, only_seq(&imp), Format::Fcp7Xml, &ExportOptions::default()).expect("export");
    assert!(String::from_utf8(bytes).unwrap().contains("<trackindex>2</trackindex>"));
}

#[test]
fn audio_sourcetrack_trackindex_2_imports_as_source_channel_1() {
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4"><sequence id="sequence-1"><name>S</name><duration>48</duration>{RATE}
  <media><audio><track><clipitem id="clipitem-1"><name>take</name>{RATE}<start>0</start><end>48</end><in>0</in><out>48</out>
    <file id="file-1"><name>take.wav</name><pathurl>file://localhost/media/take.wav</pathurl>{RATE}<duration>48</duration><media><audio><channelcount>2</channelcount></audio></media></file>
    <sourcetrack><mediatype>audio</mediatype><trackindex>2</trackindex></sourcetrack>
  </clipitem></track></audio></media>
</sequence></xmeml>"#
    );
    let (imp, _) = import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    let seq = imp.project.sequence(only_seq(&imp)).unwrap();
    assert_eq!(seq.tracks(TrackKind::Audio)[0].items[0].source_channels, vec![1u16]);
}

/// #463: Premiere writes a stereo file split onto two mono tracks as clip items with `trackindex` 1 and 2;
/// a file used only with `trackindex` 1 is a stereo clip and keeps the default (all channels) mapping.
#[test]
fn audio_trackindex_1_is_channel_0_only_when_the_file_is_split() {
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4"><sequence id="sequence-1"><name>S</name><duration>48</duration>{RATE}
  <media><audio>
  <track><clipitem id="clipitem-1"><name>take</name>{RATE}<start>0</start><end>48</end><in>0</in><out>48</out>
    <file id="file-1"><name>take.wav</name><pathurl>file://localhost/media/take.wav</pathurl>{RATE}<duration>48</duration><media><audio><channelcount>2</channelcount></audio></media></file>
    <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>
  </clipitem>
  <clipitem id="clipitem-3"><name>other</name>{RATE}<start>48</start><end>96</end><in>0</in><out>48</out>
    <file id="file-2"><name>other.wav</name><pathurl>file://localhost/media/other.wav</pathurl>{RATE}<duration>48</duration><media><audio><channelcount>2</channelcount></audio></media></file>
    <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>
  </clipitem></track>
  <track><clipitem id="clipitem-2"><name>take</name>{RATE}<start>0</start><end>48</end><in>0</in><out>48</out>
    <file id="file-1"/>
    <sourcetrack><mediatype>audio</mediatype><trackindex>2</trackindex></sourcetrack>
  </clipitem></track>
  </audio></media>
</sequence></xmeml>"#
    );
    let (imp, _) = import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    let seq = imp.project.sequence(only_seq(&imp)).unwrap();
    let a1 = &seq.tracks(TrackKind::Audio)[0].items;
    assert_eq!(a1[0].source_channels, vec![0u16]);
    assert!(a1[1].source_channels.is_empty(), "{:?}", a1[1].source_channels);
    assert_eq!(seq.tracks(TrackKind::Audio)[1].items[0].source_channels, vec![1u16]);
}

/// A Premiere-style stereo file split onto two mono tracks (A1 = `trackindex` 1, A2 = 2).
fn split_stereo_doc(pan_a1: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4"><sequence id="sequence-1"><name>S</name><duration>48</duration>{RATE}
  <media><audio>
  <track currentExplodedTrackIndex="0" totalExplodedTrackCount="2" premiereTrackType="Stereo"><clipitem id="clipitem-1"><name>sfx</name>{RATE}<start>0</start><end>48</end><in>0</in><out>48</out>
    <file id="file-1"><name>sfx.wav</name><pathurl>file://localhost/media/sfx.wav</pathurl>{RATE}<duration>48</duration><media><audio><channelcount>2</channelcount></audio></media></file>
    <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>{pan_a1}
  </clipitem><outputchannelindex>1</outputchannelindex></track>
  <track currentExplodedTrackIndex="1" totalExplodedTrackCount="2" premiereTrackType="Stereo"><clipitem id="clipitem-2"><name>sfx</name>{RATE}<start>0</start><end>48</end><in>0</in><out>48</out>
    <file id="file-1"/>
    <sourcetrack><mediatype>audio</mediatype><trackindex>2</trackindex></sourcetrack>
  </clipitem><outputchannelindex>2</outputchannelindex></track>
  </audio></media>
</sequence></xmeml>"#
    )
}

fn balances(imp: &Imported) -> Vec<f64> {
    let seq = imp.project.sequence(only_seq(imp)).unwrap();
    seq.tracks(TrackKind::Audio)
        .iter()
        .flat_map(|t| &t.items)
        .map(|i| i.effect("panner").and_then(|e| e.param("balance")).and_then(|p| p.value.as_f64()).unwrap_or(0.0))
        .collect()
}

/// #371: the halves of a split stereo file played centred, so both channels summed on both sides
/// (+3 dB for a stereo effect, +6 dB for dual-mono dialogue). They now play on their own side.
#[test]
fn split_stereo_halves_are_panned_to_their_side() {
    let (imp, _) = import(split_stereo_doc("").as_bytes(), Format::Fcp7Xml, None).unwrap();
    assert_eq!(balances(&imp), vec![-100.0, 100.0]);
}

/// An Audio Pan filter on a split half still wins.
#[test]
fn split_stereo_half_keeps_its_audio_pan() {
    let pan = r#"<filter><effect><name>Audio Pan</name><effectid>audiopan</effectid><effectcategory>audiopan</effectcategory><effecttype>audiopan</effecttype><mediatype>audio</mediatype>
      <parameter><parameterid>pan</parameterid><name>Pan</name><valuemin>-1</valuemin><valuemax>1</valuemax><value>0</value></parameter></effect></filter>"#;
    let (imp, _) = import(split_stereo_doc(pan).as_bytes(), Format::Fcp7Xml, None).unwrap();
    assert_eq!(balances(&imp), vec![0.0, 100.0]);
}

/// A centred one-channel clip (Breakout to Mono) round-trips centred: export writes its Audio Pan.
#[test]
fn centred_mono_breakout_round_trips_centred() {
    let r = FrameRate::FPS_23_976;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.wav", false, true, r);
    let s = sequence(&mut p, "t", r, false);
    let left = clip(&mut p, s, TrackKind::Audio, 0, a, 0..24, 0);
    let right = clip(&mut p, s, TrackKind::Audio, 1, a, 0..24, 0);
    for (id, ch) in [(left, 0u16), (right, 1u16)] {
        let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(id).unwrap();
        it.source_channels = vec![ch];
    }
    let (imp, xml, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
    assert_eq!(balances(&imp), vec![0.0, 0.0], "{xml}");
}

/// A `timebase` near `i64::MAX` made a rate of ~9e18 per second: with `ntsc` the importer multiplied it by
/// 1000 (overflow), without it the export overflowed adding 1 to a clamped frame index. The timebase is
/// limited instead, and the document imports and exports.
#[test]
fn absurd_timebase_is_bounded() {
    for (tb, ntsc) in [("9223372036854775807", "TRUE"), ("9223372036854775807", "FALSE"), ("4294967296", "FALSE"), ("-5", "TRUE")] {
        let doc = format!(
            r#"<?xml version="1.0"?><xmeml version="4"><sequence id="s"><name>S</name><rate><timebase>{tb}</timebase><ntsc>{ntsc}</ntsc></rate>
<timecode><rate><timebase>{tb}</timebase><ntsc>{ntsc}</ntsc></rate><string>01:00:00:00</string><frame>90000</frame></timecode>
<media><video><track><clipitem id="c"><name>A</name><start>0</start><end>100</end><in>0</in><out>100</out>
<file id="f"><name>a.mov</name><pathurl>file:///tmp/a.mov</pathurl><rate><timebase>{tb}</timebase><ntsc>{ntsc}</ntsc></rate><media><video/></media></file>
<marker><name>m</name><in>5</in><out>-1</out></marker></clipitem></track></video></media></sequence></xmeml>"#
        );
        let (imported, _) = import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap_or_else(|e| panic!("{tb} {ntsc}: {e}"));
        for seq in &imported.sequences {
            for format in [Format::Fcp7Xml, Format::Fcpxml, Format::Edl, Format::Otio] {
                export(&imported.project, *seq, format, &ExportOptions::default()).unwrap_or_else(|e| panic!("{tb} {ntsc} {format:?}: {e}"));
            }
        }
    }
}

/// A start timecode of 18446744073709551615 frames saturates to `i64::MAX`; the EDL export then
/// overflowed adding frame numbers to it. Out-of-range start timecodes are reset with a warning.
#[test]
fn absurd_start_timecode_is_bounded() {
    let doc = r#"<?xml version="1.0"?><xmeml version="4"><sequence id="s"><name>S</name><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate>
<timecode><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate><string>00:00:00:00</string><frame>18446744073709551615</frame></timecode>
<media><video><track><clipitem id="c"><name>A</name><start>0</start><end>100</end><in>0</in><out>100</out>
<file id="f"><name>a.mov</name><pathurl>file:///tmp/a.mov</pathurl><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate>
<timecode><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate><string>00:00:00:00</string><frame>18446744073709551615</frame></timecode><media><video/></media></file>
</clipitem></track></video></media></sequence></xmeml>"#;
    let (imported, report) = import(doc.as_bytes(), Format::Fcp7Xml, None).expect("import succeeds");
    for seq in &imported.sequences {
        for format in [Format::Edl, Format::Fcpxml, Format::Fcp7Xml, Format::Otio] {
            export(&imported.project, *seq, format, &ExportOptions::default()).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        }
        assert_eq!(imported.project.sequence(*seq).map(|s| s.start_timecode), Some(0));
    }
    assert!(report.mentions("out-of-range start timecode"), "{report}");
}

#[test]
fn deeply_nested_sequence_chain_imports_without_unbounded_recursion() {
    // sequence-0 uses sequence-1, which uses sequence-2, ... : an acyclic chain of 400
    // definitions, each one level of native recursion in the importer.
    let n = 400;
    let mut doc = String::from("<?xml version=\"1.0\"?><!DOCTYPE xmeml><xmeml version=\"4\"><project><name>P</name><children>");
    for i in 0..n {
        doc.push_str(&format!(
            "<sequence id=\"sequence-{i}\"><name>S{i}</name><rate><timebase>24</timebase></rate><duration>24</duration><media><video><track>\
             <clipitem id=\"clipitem-{i}\"><name>nest</name><start>0</start><end>24</end><in>0</in><out>24</out><sequence id=\"sequence-{}\"/></clipitem>\
             </track></video></media></sequence>",
            i + 1
        ));
    }
    doc.push_str("</children></project></xmeml>");
    let (imp, rep) = filmcraft_interchange::import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    assert!(rep.mentions("nested too deeply"), "{rep:?}");
    assert!(imp.project.sequences().count() > filmcraft_interchange::MAX_NESTING_DEPTH);
}

#[test]
fn a_sequence_cut_off_by_the_depth_limit_is_complete_when_reached_higher_up() {
    // sequence-0 … sequence-65 form a chain. Importing sequence-0 first reaches sequence-63 at the
    // depth limit, so sequence-64 is left out of it; sequence-63 is also listed on its own, where
    // sequence-64 fits, and must not keep the incomplete copy.
    let n = 66;
    let mut doc = String::from("<?xml version=\"1.0\"?><!DOCTYPE xmeml><xmeml version=\"4\"><project><name>P</name><children>");
    for i in 0..n {
        let nested = if i + 1 < n {
            format!(
                "<clipitem id=\"clipitem-{i}\"><name>nest</name><start>0</start><end>24</end><in>0</in><out>24</out><sequence id=\"sequence-{}\"/></clipitem>",
                i + 1
            )
        } else {
            String::new()
        };
        doc.push_str(&format!(
            "<sequence id=\"sequence-{i}\"><name>S{i}</name><rate><timebase>24</timebase></rate><duration>24</duration><media><video><track>{nested}</track></video></media></sequence>"
        ));
    }
    doc.push_str("</children></project></xmeml>");
    let (imp, rep) = filmcraft_interchange::import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    assert!(rep.mentions("nested too deeply"), "{rep:?}");
    let s63 = imp.project.sequences().find(|i| i.name == "S63").and_then(|i| imp.project.sequence(i.id)).unwrap();
    assert_eq!(s63.video_tracks[0].items.len(), 1, "sequence-63 keeps its nested sequence-64");
}

#[test]
fn a_nested_clip_left_out_by_the_depth_limit_stays_as_an_offline_placeholder_with_its_extent() {
    let n = 400;
    let mut doc = String::from("<?xml version=\"1.0\"?><!DOCTYPE xmeml><xmeml version=\"4\"><project><name>P</name><children>");
    for i in 0..n {
        doc.push_str(&format!(
            "<sequence id=\"sequence-{i}\"><name>S{i}</name><rate><timebase>24</timebase></rate><duration>24</duration><media><video><track>\
             <clipitem id=\"clipitem-{i}\"><name>nest</name><start>0</start><end>24</end><in>0</in><out>24</out><sequence id=\"sequence-{}\"/></clipitem>\
             </track></video></media></sequence>",
            i + 1
        ));
    }
    doc.push_str("</children></project></xmeml>");
    let (imp, rep) = filmcraft_interchange::import(doc.as_bytes(), Format::Fcp7Xml, None).unwrap();
    assert!(rep.mentions("left out; imported offline"), "{rep:?}");
    let p = &imp.project;
    let placeholder = p
        .sequences()
        .filter_map(|i| p.sequence(i.id))
        .flat_map(|s| s.video_tracks.iter().flat_map(|t| t.items.iter()))
        .find(|ti| p.item(ti.item).and_then(|i| i.as_media()).is_some_and(|m| m.offline))
        .expect("an offline placeholder");
    assert!(placeholder.duration > Tick::ZERO, "the clip keeps its length");
}

#[test]
fn a_huge_link_group_does_not_write_quadratic_links() {
    let r = FrameRate::FPS_29_97;
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let s = sequence(&mut p, "Main", r, true);
    let ids: Vec<_> = (0..300).map(|i| clip(&mut p, s, TrackKind::Audio, 0, a, 0..10, i * 10)).collect();
    link(&mut p, s, &ids);
    // the truncation warning is reported by the export, so it is the export's report that is checked
    let (bytes, rep) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).expect("export");
    let text = String::from_utf8(bytes).expect("utf-8");
    // only the first 64 clips are linked, each to the 64 members: the other 236 stay unlinked
    assert_eq!(text.matches("<linkclipref>").count(), 64 * 64);
    assert!(rep.has_warnings(), "{rep}");
}

/// #6503: FCP7 XML comes from a reference that keeps a Convolution Reverb's channels apart, so a
/// reverb read from it carries the `reference_stereo` flag, whether or not the one written had it.
/// Exporting one without the flag (it sums to mono) says the file cannot keep that; one with it
/// needs no note.
#[test]
fn convolution_reverb_read_from_xml_is_true_stereo() {
    for flagged in [false, true] {
        let (mut p, s) = rich_project();
        let first = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
        let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(first).unwrap();
        let mut fx = filmcraft_project::find_effect("convolution_reverb").unwrap().instance();
        if !flagged {
            fx.params.remove("reference_stereo");
        }
        it.effects.push(fx);
        let (_, rep) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).expect("export");
        let (imp, text, _) = roundtrip(&p, s, Format::Fcp7Xml, &ExportOptions::default());
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let after: Vec<_> = q.audio_tracks.iter().flat_map(|t| &t.items).flat_map(|i| &i.effects).filter(|e| e.effect == "convolution_reverb").collect();
        assert_eq!(after.len(), 1, "{text}");
        assert_eq!(after[0].param("reference_stereo").and_then(|p| p.value.as_bool()), Some(true));
        assert_eq!(rep.to_string().contains("Convolution Reverb"), !flagged, "flagged {flagged}: {rep}");
    }
}

/// #6503: the Convolution Reverb note covers every sequence the file writes: the exported one and
/// each one its clips reach. A reverb inside a child placed on A1 of the parent comes back true
/// stereo too, so it is named once however many clips use the child; a sequence no clip reaches is
/// not written and adds nothing; a flagged reverb never warns.
#[test]
fn convolution_reverb_in_a_nested_sequence_warns_once() {
    let note = "sums its input to mono";
    let reverb = |flagged: bool| {
        let mut fx = filmcraft_project::find_effect("convolution_reverb").unwrap().instance();
        if !flagged {
            fx.params.remove("reference_stereo");
        }
        fx
    };
    // (reverb flagged, child used twice, unused sequence carries the reverb, parent reached) -> warns
    for (flagged, twice, unused_only, expect) in
        [(false, false, false, true), (false, true, false, true), (true, true, false, false), (false, true, true, false)]
    {
        for format in [Format::Fcp7Xml, Format::Fcpxml] {
            let r = FrameRate::FPS_24;
            let mut p = filmcraft_project::Project::new("P");
            let a = media(&mut p, "/m/a.mov", false, true, r);
            let child = sequence(&mut p, "Child", r, false);
            let target = if unused_only { sequence(&mut p, "Unused", r, false) } else { child };
            let c = clip(&mut p, target, TrackKind::Audio, 0, a, 0..48, 0);
            p.sequence_mut(target).unwrap().find_item_mut(c).unwrap().1.effects.push(reverb(flagged));
            if unused_only {
                clip(&mut p, child, TrackKind::Audio, 0, a, 0..48, 0);
            }
            let s = sequence(&mut p, "Parent", r, false);
            clip(&mut p, s, TrackKind::Audio, 0, child, 0..48, 0);
            if twice {
                clip(&mut p, s, TrackKind::Audio, 0, child, 48..96, 0);
            }
            let (_, rep) = export(&p, s, format, &ExportOptions::default()).expect("export");
            let n = rep.to_string().matches(note).count();
            assert_eq!(n, usize::from(expect), "{format:?} flagged {flagged} twice {twice} unused {unused_only}: {rep}");
        }
    }
}

/// #6503: the XML writers export a nested child at any depth, so the note follows them: a reverb
/// `links` sequences below the exported one is named whether that is 16 or 17 levels down.
#[test]
fn convolution_reverb_deep_in_a_nested_chain_warns() {
    for links in [16usize, 17, 20] {
        for format in [Format::Fcp7Xml, Format::Fcpxml] {
            let r = FrameRate::FPS_24;
            let mut p = filmcraft_project::Project::new("P");
            let a = media(&mut p, "/m/a.mov", false, true, r);
            let mut below = sequence(&mut p, "Leaf", r, false);
            let c = clip(&mut p, below, TrackKind::Audio, 0, a, 0..48, 0);
            let mut fx = filmcraft_project::find_effect("convolution_reverb").unwrap().instance();
            fx.params.remove("reference_stereo");
            p.sequence_mut(below).unwrap().find_item_mut(c).unwrap().1.effects.push(fx);
            for level in (0..links).rev() {
                let parent = sequence(&mut p, &format!("L{level}"), r, false);
                clip(&mut p, parent, TrackKind::Audio, 0, below, 0..48, 0);
                below = parent;
            }
            let (_, rep) = export(&p, below, format, &ExportOptions::default()).expect("export");
            assert_eq!(rep.to_string().matches("sums its input to mono").count(), 1, "{format:?} links {links}: {rep}");
        }
    }
}
