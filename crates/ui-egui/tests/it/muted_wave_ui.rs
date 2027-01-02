//! Headless UI tests of the waveforms painted on Timeline audio clips, on a generated tone.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, driver, egui_rect, save_shot, with_shots};
use filmcraft_engine::Session;
use serde_json::{Value, json};

driver!(Driver);

const SR: u32 = 48_000;

impl Driver {
    /// A sequence with four seconds of a tone on A1, shown across the Timeline; the tone's clip.
    fn with_tone(dir: &tempfile::TempDir) -> (Self, u64) {
        let path = dir.path().join("tone.wav");
        // both channels, sample by sample
        let samples: Vec<f32> = (0..4 * SR).flat_map(|i| [(i as f32 * 440.0 / SR as f32 * std::f32::consts::TAU).sin() * 0.5; 2]).collect();
        std::fs::write(&path, filmcraft_engine::previews::write_wav_f32(&samples, SR)).unwrap();
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"fps": 25, "width": 640, "height": 360})).unwrap();
        let mut d = Self::open(session, with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let item: Value = d.exec("file.import", json!({"paths": [path]}))["items"][0].clone();
        d.ok("ui.set", json!({"timeline": {"audioTrackHeight": 120.0}}));
        d.exec("timeline.place", json!({"item": item, "track": "A1", "time": 0}));
        d.ok("ui.set", json!({"timeline": {"pps": 140.0, "scroll": 0.0}}));
        d.frames(3);
        let seq = d.harness.state().session.active_sequence().unwrap();
        let clip = seq.audio_tracks[0].items[0].id.0;
        (d, clip)
    }

    /// The highest column of the waveform painted on `clip`, as a share of the clip's height; 0 with none.
    fn wave_height(&mut self, clip: u64) -> f32 {
        fn highest(shape: &egui::Shape, within: egui::Rect) -> f32 {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().map(|s| highest(s, within)).fold(0.0, f32::max),
                // a column is a rectangle of four vertices
                egui::Shape::Mesh(mesh) => mesh
                    .vertices
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|column| column.iter().all(|v| within.expand(1.0).contains(v.pos)))
                    .map(|[top, _, bottom, _]| (bottom.pos.y - top.pos.y) / within.height())
                    .fold(0.0, f32::max),
                _ => 0.0,
            }
        }
        self.frames(2);
        let id = format!("timeline.clip.{clip}");
        let within = egui_rect(self.element_rect(&id).unwrap_or_else(|| panic!("no {id}")));
        self.harness.output().shapes.iter().map(|c| highest(&c.shape, within)).fold(0.0, f32::max)
    }
}

/// A clip muted in Essential Sound is silent, and its waveform shows that; unmuted, the waveform is back.
#[test]
fn a_clip_muted_in_essential_sound_is_flat() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, clip) = Driver::with_tone(&dir);
    d.wait_until("the source's waveform", |d| d.wave_height(clip) > 0.2);
    let heard = d.wave_height(clip);
    d.exec("essentialSound.setType", json!({"clips": [clip], "type": "dialogue"}));
    d.exec("essentialSound.set", json!({"clips": [clip], "key": "mute", "value": true}));
    let muted = d.wave_height(clip);
    save_shot(&mut d, 30, "essential-muted.png");
    assert!(muted < 0.05 * heard, "nothing is heard: {muted} of {heard}");
    d.exec("essentialSound.set", json!({"clips": [clip], "key": "mute", "value": false}));
    assert!((d.wave_height(clip) - heard).abs() < 1e-3, "unmuted");
}
