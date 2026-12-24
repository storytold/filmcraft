use std::sync::Arc;

use filmcraft_media::MediaSource;
use filmcraft_project::{Param, ParamValue, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use super::*;

/// A sequence of 600 clips, enough to be read back on other threads.
fn long_cut() -> Project {
    let mut p = Project::new("Cut");
    let rate = FrameRate::FPS_24;
    let matte = filmcraft_project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] });
    let media = filmcraft_project::MediaClip {
        media: matte,
        info: filmcraft_media::generators::GeneratorSource::new(filmcraft_media::Generator::BlackVideo, 1920, 1080, rate, rate.tick_of(1000)).info().clone(),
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
    let item = p.add_item("Matte", filmcraft_project::Label::Violet, ItemKind::Media(Box::new(media)), None);
    let seq = p.new_sequence("Main", SequenceSettings { frame_rate: rate, ..Default::default() }, 1, 1, None);
    for k in 0..WORTH_THREADS as i64 + 100 {
        let mut clip = p.make_track_item(item, TrackKind::Video, rate.tick_of(k), TimeRange::new(Tick::ZERO, rate.tick_of(1)), rate).unwrap();
        clip.name = format!("Clip {k}");
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
    }
    p
}

fn sequence(p: &mut Project) -> &mut filmcraft_project::Sequence {
    p.items.values_mut().find_map(|i| i.as_sequence_mut()).unwrap()
}

/// Saved as [`encode_checked`] does with and without other threads: the same answer.
fn checked(p: &Project) -> Result<Vec<u8>, Unopenable> {
    let [alone, helped] = [0, 4].map(|helpers| encode_with_helpers(p, None, false, helpers));
    match (&alone, &helped) {
        (Ok(a), Ok(b)) => assert_eq!(a, b),
        (Err(a), Err(b)) => assert_eq!((&a.why, &a.bytes), (&b.why, &b.bytes)),
        _ => panic!("{alone:?} alone, {helped:?} with help"),
    }
    helped
}

#[test]
fn a_project_that_opens_is_encoded_as_before() {
    let mut p = long_cut();
    // a point on "auto" is written as null, and read back as that
    let clip = &mut sequence(&mut p).video_tracks[0].items[7];
    let motion = clip.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
    let auto = filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(f64::NAN, f64::NAN));
    motion.params.insert("position".into(), Param::new(auto));
    let bytes = checked(&p).unwrap();
    assert!(bytes.windows(4).any(|w| w == b"null"), "the premise");
    assert_eq!(bytes, crate::encode(&p, false));
}

/// What opening refuses is refused, wherever in the project it is, and named.
#[test]
fn a_project_that_does_not_open_is_refused_and_says_where() {
    let inf = f64::INFINITY;
    type Break = Box<dyn Fn(&mut Project)>;
    let cases: Vec<(&str, Break)> = vec![
        (
            "sequence `Main`, Video 1, clip `Clip 599`: Motion, Scale holds",
            Box::new(move |p| {
                let clip = &mut sequence(p).video_tracks[0].items[599];
                let motion = clip.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
                motion.params.insert("scale".into(), Param::new(ParamValue::Float(inf)));
            }),
        ),
        ("sequence `Main`, track Audio 1 holds", Box::new(move |p| sequence(p).audio_tracks[0].volume_db = inf)),
        ("sequence `Main`: sequence marks", Box::new(|p| sequence(p).mark_in = Some(Tick(i64::MAX)))),
        ("sequence `Main`, Video 1, clip `Clip 3` is outside", Box::new(|p| sequence(p).video_tracks[0].items[3].start = Tick(i64::MAX))),
        (
            "`Matte` holds",
            Box::new(|p| {
                let media = p.items.values_mut().find_map(|i| i.as_media_mut()).unwrap();
                media.media = filmcraft_project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color: [f32::INFINITY, 0.0, 0.0, 1.0] });
            }),
        ),
        ("the project's settings hold", Box::new(move |p| p.settings.title_safe.0 = inf)),
        ("project ID space exhausted", Box::new(|p| p.next_id = u64::MAX)),
    ];
    for (place, damage) in cases {
        let mut p = long_cut();
        checked(&p).unwrap();
        damage(&mut p);
        let refused = checked(&p).expect_err(place);
        assert!(refused.why.contains(place), "{refused}");
        assert_eq!(refused.bytes, crate::encode(&p, false), "all of it is there to be kept");
        assert!(crate::decode(&refused.bytes).is_err());
    }
}

/// Reading back never refuses what opens: every project file in the repository is saved again.
#[test]
fn every_fixture_is_saved_again() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut seen = 0;
    for file in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "fcproj")) {
        let p = crate::decode(&std::fs::read(&file).unwrap()).unwrap().project;
        encode_checked(&p, None, false).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        // the pieces say so too, so that a large project like it isn't read twice
        let mut pieces = vec![Piece::Envelope(&p)];
        p.items.values().for_each(|item| add_pieces(item, &mut pieces));
        assert!(pieces.iter().all(piece_reads), "{}", file.display());
        seen += 1;
    }
    assert!(seen >= 7, "{seen}");
}

/// A record of a project folder is refused as the file is.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_folder_record_is_refused_as_the_file_is() {
    let mut p = long_cut();
    let record = |p: &Project| p.items.values().map(item_to_value).collect::<Result<Vec<_>, _>>();
    let values: Vec<_> = p.items.values().map(|i| serde_json::to_value(i).unwrap()).collect();
    assert_eq!(record(&p).unwrap(), values);
    let id = *p.items.iter().find(|(_, i)| i.as_sequence().is_some()).unwrap().0;
    let ItemKind::Sequence(q) = &mut p.items.get_mut(&id).unwrap().kind else { unreachable!() };
    Arc::make_mut(q).audio_tracks[0].pan = f64::NEG_INFINITY;
    assert!(record(&p).unwrap_err().contains("track Audio 1"));
}
