//! Headless UI tests of what a clip's waveform in the Timeline shows of the clip's sound, on generated tones.

use crate::support::{Drive, Launch, builder, driver, egui_rect, with_shots};
use filmcraft_engine::Session;
use filmcraft_project::multicam::{Camera, MulticamAudio, MulticamSel, MulticamSource};
use filmcraft_project::{ItemId, TrackId, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

driver!(Driver);

const SR: usize = 48_000;

fn ticks(seconds: f64) -> i64 {
    (seconds * TICKS_PER_SECOND as f64) as i64
}

impl Driver {
    /// Puts the sound on `track` of the open sequence and gives its clip.
    fn place(&mut self, item: &Value, track: &str) -> u64 {
        self.exec("timeline.place", json!({"item": item, "track": track, "time": 0}))["clips"][0].as_u64().expect("the clip")
    }

    /// The audio clips of the open sequence, from left to right.
    fn clips(&mut self) -> Vec<u64> {
        let mut clips: Vec<TrackItem> = self.app().session.active_sequence().unwrap().audio_tracks.iter().flat_map(|t| &t.items).cloned().collect();
        clips.sort_by_key(|it| it.start);
        clips.iter().map(|it| it.id.0).collect()
    }

    /// Changes the project in one step of the history.
    fn change(&mut self, change: impl FnOnce(&mut filmcraft_project::Project)) {
        let edit = |p: &mut filmcraft_project::Project, _: &mut _| {
            change(p);
            Ok(())
        };
        self.app().session.edit("Change", edit).unwrap();
    }

    /// Gives `clips` of the open sequence the camera `angle`.
    fn switch(&mut self, clips: &[u64], angle: u32) {
        let sequence = self.app().session.state.active_sequence.unwrap();
        self.change(|p| {
            for it in p.sequence_mut(sequence).unwrap().audio_tracks.iter_mut().flat_map(|t| &mut t.items) {
                if clips.contains(&it.id.0) {
                    it.multicam = Some(MulticamSel { enabled: true, angle });
                }
            }
        });
    }

    /// Shows 5 seconds of the timeline from `start`.
    fn view(&mut self, start: f64) {
        self.ok("ui.set", json!({"timeline": {"pps": 140.0, "scroll": start}}));
        self.frames(3);
    }

    /// The highest column of the waveform painted on `clip`, as a share of the clip's height; 0 with none painted.
    fn height(&mut self, clip: u64) -> f32 {
        fn walk(shape: &egui::Shape, within: egui::Rect, tallest: &mut f32) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, tallest)),
                egui::Shape::Mesh(mesh) if within.expand(1.0).contains_rect(mesh.calc_bounds()) => {
                    for column in mesh.vertices.as_chunks::<4>().0 {
                        let (low, high) = column.iter().fold((f32::MIN, f32::MAX), |(l, h), v| (l.max(v.pos.y), h.min(v.pos.y)));
                        *tallest = tallest.max((low - high) / within.height());
                    }
                }
                _ => {}
            }
        }
        self.frames(1);
        let Some(shown) = self.element_rect(&format!("timeline.clip.{clip}")) else { return 0.0 };
        let mut tallest = 0.0;
        self.harness.output().shapes.iter().for_each(|c| walk(&c.shape, egui_rect(shown), &mut tallest));
        tallest
    }

    /// A multi-camera source of a loud camera 1 and a quiet camera 2, and two clips of it, of 2 s each, the sound being
    /// heard as `audio` says. Gives the source and the clips, which both play camera 1.
    fn two_cameras(dir: &tempfile::TempDir, audio: MulticamAudio) -> (Self, ItemId, Vec<u64>) {
        let path = dir.path().join("tone.wav");
        let samples: Vec<f32> = (0..4 * SR).flat_map(|i| [((i as f64 * 440.0 / SR as f64 * std::f64::consts::TAU).sin() * 0.5) as f32; 2]).collect();
        std::fs::write(&path, filmcraft_engine::previews::write_wav_f32(&samples, SR as u32)).unwrap();
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"fps": 25, "width": 640, "height": 360})).unwrap();
        let mut d = Self::open(session, with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        // a linear scale, so that a height is the level
        d.app().ui.extras.dynamic_waveforms = false;
        let item = d.exec("file.import", json!({"paths": [path]}))["items"][0].clone();
        d.ok("ui.set", json!({"timeline": {"audioTrackHeight": 120.0}}));
        let loud = d.place(&item, "A1");
        let quiet = d.place(&item, "A2");
        d.exec("timeline.select", json!({"clips": [loud, quiet]}));
        d.exec("clip.nest", json!({"name": "Cameras"}));
        let nest = d.app().session.active_sequence().unwrap().audio_tracks.iter().flat_map(|t| &t.items).next().expect("the nest").clone();
        d.exec("timeline.razor", json!({"clip": nest.id.0, "time": ticks(2.0)}));
        d.change(|p| {
            let source = p.sequence_mut(nest.item).unwrap();
            // a camera is an angle for its video track; the nest of two sounds has none, so these are only names
            let tracks: Vec<_> = source.audio_tracks.iter().map(|t| t.id).zip(900..).map(|(audio, video)| (TrackId(video), audio)).collect();
            for it in source.audio_tracks.get_mut(1).into_iter().flat_map(|t| &mut t.items) {
                it.gain_db = -18.0;
            }
            let camera = |(video, audio)| Camera { name: "camera".into(), video_track: Some(video), audio_tracks: vec![audio], enabled: true, source: None };
            source.multicam = Some(MulticamSource { cameras: tracks.into_iter().map(camera).collect(), audio, sync: String::new() });
        });
        let parts = d.clips();
        assert_eq!(parts.len(), 2, "the premise");
        d.switch(&parts, 0);
        d.view(0.0);
        (d, nest.item, parts)
    }
}

/// Two clips of one multi-camera source that switches audio play different cameras, and show them.
#[test]
fn clips_of_a_multi_camera_source_show_the_camera_they_play() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, source, parts) = Driver::two_cameras(&dir, MulticamAudio::SwitchAudio);
    d.wait_until("both waveforms", |d| parts.iter().all(|p| d.height(*p) > 0.3));
    // to a camera not heard yet: the clip is never blank, and its wave becomes the new camera's
    d.switch(&parts[1..], 1);
    let held = d.height(parts[1]);
    assert!(held > 0.03, "right after the switch: {held}");
    d.wait_until("the quiet camera's waveform", |d| {
        let (first, second) = (d.height(parts[0]), d.height(parts[1]));
        first > 0.3 && second > 0.03 && second < 0.3 * first
    });
    // with all cameras heard, both show the two together, which is louder than camera 1 alone: its list, borrowed until
    // theirs is made, does not pass for it
    let loud = d.height(parts[0]);
    d.change(|p| p.sequence_mut(source).unwrap().multicam.as_mut().unwrap().audio = MulticamAudio::AllCameras);
    d.wait_until("both cameras in both", |d| {
        let (first, second) = (d.height(parts[0]), d.height(parts[1]));
        first > loud + 0.02 && second > loud + 0.02
    });
}

/// A source that plays its first camera or all of them sounds the same whichever angle a clip shows: switching it keeps
/// the wave on show and reads the source's peak list no second time. A change of that setting makes the list again.
#[test]
fn switching_the_camera_of_a_source_that_keeps_its_sound_keeps_the_wave() {
    for audio in [MulticamAudio::Camera1, MulticamAudio::AllCameras] {
        let dir = tempfile::tempdir().unwrap();
        let (mut d, source, parts) = Driver::two_cameras(&dir, audio);
        d.wait_until("both waveforms", |d| parts.iter().all(|p| d.height(*p) > 0.3));
        let lists = |d: &mut Driver| (1..8).filter_map(|k| d.app().tl.peaks.get((source, k))).collect::<Vec<_>>();
        let (before, read) = (d.height(parts[1]), lists(&mut d));
        d.switch(&parts[1..], 1);
        assert_eq!(d.height(parts[1]), before, "{audio:?}: on the next frame");
        d.frames(20);
        let now = lists(&mut d);
        assert!(now.len() == 1 && read.len() == 1 && std::sync::Arc::ptr_eq(&now[0], &read[0]), "{audio:?}: one list for every angle, read once");
        // the same list, made again, when the source is set to the other of the two
        let other = if audio == MulticamAudio::Camera1 { MulticamAudio::AllCameras } else { MulticamAudio::Camera1 };
        d.change(|p| p.sequence_mut(source).unwrap().multicam.as_mut().unwrap().audio = other);
        d.wait_until("the other setting's waveform", |d| (d.height(parts[1]) - before).abs() > 0.02);
    }
}

/// A change inside a source reaches the clip of each camera, also one out of view while the other's new wave is made,
/// and so does a change of the tracks a camera has.
#[test]
fn a_change_inside_a_source_reaches_the_camera_out_of_view() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, source, parts) = Driver::two_cameras(&dir, MulticamAudio::SwitchAudio);
    d.switch(&parts[1..], 1);
    // the second clip far off, so that each can be shown alone
    let sequence = d.app().session.state.active_sequence.unwrap();
    d.change(|p| {
        for it in p.sequence_mut(sequence).unwrap().audio_tracks.iter_mut().flat_map(|t| &mut t.items) {
            if it.id.0 == parts[1] {
                it.start = Tick(ticks(30.0));
            }
        }
    });
    d.view(0.0);
    d.wait_until("camera 1's waveform", |d| d.height(parts[0]) > 0.3);
    let first = d.height(parts[0]);
    d.view(29.0);
    d.wait_until("camera 2's waveform", |d| (0.03..0.2).contains(&d.height(parts[1])));
    let second = d.height(parts[1]);
    d.view(0.0);
    d.change(|p| p.sequence_mut(source).unwrap().audio_tracks.iter_mut().flat_map(|t| &mut t.items).for_each(|it| it.gain_db -= 12.0));
    d.wait_until("camera 1's new waveform", |d| d.height(parts[0]) < 0.8 * first);
    d.view(29.0);
    d.wait_until("camera 2's new waveform", |d| {
        let now = d.height(parts[1]);
        now > 0.0 && now < 0.6 * second
    });
    // camera 2 takes camera 1's track, the source's audio setting as it was
    let quiet = d.height(parts[1]);
    d.change(|p| {
        let cameras = &mut p.sequence_mut(source).unwrap().multicam.as_mut().unwrap().cameras;
        let tracks = cameras[0].audio_tracks.clone();
        cameras[1].audio_tracks = tracks;
    });
    d.wait_until("the other track's waveform", |d| d.height(parts[1]) > 2.0 * quiet);
}
