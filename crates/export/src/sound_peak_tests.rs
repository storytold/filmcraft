//! Sound over 0 dB is said at the end of an export, and the sound in the file is not changed for it.

use std::sync::Arc;

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

use crate::{ExportSettings, Format, Progress, Report, export};

/// A tone at `db` for half a second from each of `starts` (seconds).
fn exported(db: f32, starts: &[i64], format: Format, name: &str) -> Report {
    let rate = FrameRate::FPS_24;
    let tone = GeneratorSource::new(Generator::Tone { hz: 440.0, db }, 320, 180, rate, Tick(2 * TICKS_PER_SECOND));
    let mut p = Project::new("x");
    let info = tone.info().clone();
    let clip = MediaClip {
        media: MediaRef::Generator(tone.generator.clone()),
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
    };
    let item = p.add_item("tone", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 1, 1, None);
    for &start in starts {
        let at = Tick(start * TICKS_PER_SECOND);
        let a = p.make_track_item(item, TrackKind::Audio, at, TimeRange::new(Tick::ZERO, rate.tick_of(12)), rate).unwrap();
        p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(a);
    }
    let mut sources = SourceMap::default();
    sources.0.insert(item, Arc::new(tone));
    let dir = std::env::temp_dir().join(format!("fc-export-peak-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name).to_string_lossy().into_owned();
    let settings = ExportSettings { format, path, ..Default::default() };
    export(&Arc::new(p), seq, &settings, &sources, &Progress::default()).unwrap()
}

fn sound_notes(report: &Report) -> Vec<&str> {
    report.warnings.iter().filter(|w| w.starts_with("Sound peaks")).map(String::as_str).collect()
}

#[test]
fn sound_over_full_scale_is_reported() {
    let aac = exported(3.5, &[0], Format::Aac, "loud.m4a");
    let [text] = &sound_notes(&aac)[..] else { panic!("{:?}", aac.warnings) };
    assert!(text.contains("+3.5 dB") && text.contains("1 place") && text.contains("00:00:00:00") && text.contains("distort"), "{text}");

    // whole numbers have flat tops
    let wav = exported(3.5, &[0, 3], Format::Wav, "loud.wav");
    let [text] = &sound_notes(&wav)[..] else { panic!("{:?}", wav.warnings) };
    assert!(text.contains("2 places") && text.contains("00:00:00:00") && text.contains("clipped"), "{text}");

    // the first place is where it is in the film, in a video export too
    let later = exported(3.5, &[2], Format::Mjpeg, "later.mov");
    let [text] = &sound_notes(&later)[..] else { panic!("{:?}", later.warnings) };
    assert!(text.contains("00:00:02:00"), "{text}");

    let quiet = exported(-0.5, &[0], Format::Wav, "quiet.wav");
    assert!(sound_notes(&quiet).is_empty(), "{:?}", quiet.warnings);
}
