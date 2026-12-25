//! Headless UI tests of multi-camera editing: the Create Multi-Camera Source Sequence, Synchronize
//! and Merge Clips dialogs, the Program monitor's Multi-Camera view (angle grid, clicking an
//! angle, Ctrl-click for video only) and live switching with the 1–9 keys while playing.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write PNGs
//! there (`multicam-*.png`).

use std::path::PathBuf;
use std::sync::Arc;

use super::media_ui::{make_movie, tmp_dir};
use crate::support::{Drive, Launch, builder, driver, save_snapshot, with_snapshots};
use filmcraft_engine::Session;
use filmcraft_engine::project::{SequenceSettings, TrackKind};
use filmcraft_media::DemoScene;
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::json;

const W: u32 = 320;
const H: u32 = 180;

/// Four cameras imported into a session with an empty 320×180 sequence "Cut".
fn session() -> (Session, Vec<u64>) {
    let dir = tmp_dir("multicam");
    let scenes = [DemoScene::OceanSunset, DemoScene::CityNight, DemoScene::Aurora, DemoScene::Forest];
    let files: Vec<PathBuf> = (0..4).map(|i| dir.join(format!("Cam {}.mov", (b'A' + i as u8) as char))).collect();
    for (f, sc) in files.iter().zip(scenes) {
        make_movie(f, sc, W, H, 96);
    }
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("Cut", SequenceSettings { width: W, height: H, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    (s, items)
}

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new(session: Session) -> Self {
        Self::open(session, with_snapshots(builder()))
    }
    /// Run frames (with short sleeps so frame workers finish) until `done`, for at most two
    /// minutes of wall-clock time.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 120 {
            if done(self) {
                return;
            }
            self.frames(1);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// Angles of the clips on V1 / A1 of the active sequence.
    fn angles(&mut self, audio: bool) -> Vec<u32> {
        let q = self.app().session.active_sequence().unwrap().clone();
        let t = if audio { &q.audio_tracks[0] } else { &q.video_tracks[0] };
        t.items.iter().map(|i| i.multicam.map_or(99, |m| m.angle)).collect()
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 3, &format!("{name}.png"));
    }
}

#[test]
fn create_multicam_dialog_view_and_live_switching() {
    let (s, items) = session();
    let mut d = Driver::new(s);
    // Create Multi-Camera Source Sequence from the Project panel selection
    d.exec("project.select", json!({"items": items}));
    let r = d.ok("ui.menu.invoke", json!({"id": "clip.createMulticam"}));
    assert_eq!(r, json!({"dialog": "multicam"}), "the reply names the dialog as it always has");
    d.frames(3);
    assert!(!d.ids("mcam.ok").is_empty());
    for id in ["mcam.name", "mcam.method.audio", "mcam.method.timecode", "mcam.audio.switch", "mcam.cameraNames.track", "mcam.processedBin", "mcam.ok"] {
        assert!(!d.ids(id).is_empty(), "{id}");
    }
    d.click("mcam.method.in");
    d.click("mcam.audio.switch");
    d.snapshot("multicam-create-dialog");
    d.click("mcam.ok");
    assert!(d.ids("mcam.ok").is_empty(), "dialog closed: {}", d.app().ui.status);
    let src = d.app().session.state.project_selection[0];
    let mc = d.app().session.project.sequence(src).unwrap().multicam.clone().unwrap();
    assert_eq!(mc.cameras.len(), 4);
    assert_eq!(mc.cameras[0].name, "Cam A.mov");
    // edit it into the sequence, open the Multi-Camera view
    d.exec("source.open", json!({"item": src.0}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.exec("source.overwrite", json!({}));
    d.exec("playhead.set", json!({"frame": 12}));
    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView"}));
    d.frames(2);
    assert!(d.app().ui.program.multicam);
    let angles = d.ids("program.multicam.angle.");
    assert_eq!(angles.len(), 4, "{angles:?}");
    d.until("grid frame", |d| {
        let k = d.app().frames.queue_len();
        k == 0
    });
    d.frames(6);
    d.snapshot("multicam-view");
    // clicking an angle switches the clip at the playhead; audio follows video when asked
    d.exec("multicam.audioFollowsVideo", json!({"enabled": true}));
    d.click("program.multicam.angle.2");
    assert_eq!(d.angles(false), [1]);
    assert_eq!(d.angles(true), [1], "audio followed");
    // An ordinary right-click leaves both tracks alone.
    let angle = d.expect_rect("program.multicam.angle.4");
    d.ok("ui.click", json!({"x": angle[0] + angle[2] / 2.0, "y": angle[1] + angle[3] / 2.0, "button": "right"}));
    d.frames(3);
    assert_eq!((d.angles(false), d.angles(true)), (vec![1], vec![1]));
    // The platform command modifier (Command on macOS, Ctrl elsewhere) switches video only.
    d.ok("ui.click", json!({"x": angle[0] + angle[2] / 2.0, "y": angle[1] + angle[3] / 2.0, "modifiers": {"command": true}}));
    d.frames(3);
    assert_eq!((d.angles(false), d.angles(true)), (vec![3], vec![1]));
    // Physical Control: video only (on macOS the runtime delivers it as a secondary click).
    let angle = d.expect_rect("program.multicam.angle.3");
    d.ok("ui.click", json!({"x": angle[0] + angle[2] / 2.0, "y": angle[1] + angle[3] / 2.0, "modifiers": {"ctrl": true}}));
    d.frames(3);
    assert_eq!((d.angles(false), d.angles(true)), (vec![2], vec![1]));
    d.until("program frame", |d| d.app().frames.queue_len() == 0);
    d.frames(6);
    d.snapshot("multicam-view-camera3");
    d.exec("playhead.set", json!({"frame": 0}));
    d.click("program.multicam.angle.1");
    // live switching: play, press 2 then 4, stop → one undo step with the recorded cuts
    let undo_before = d.app().session.history.undo.len();
    d.app().audio = Some(super::playback_clock_ui::stepped_audio(2_000)); // one 24 fps frame per poll
    d.ok("ui.playback", json!({"action": "play"}));
    d.until("recording", |d| d.app().session.mcrec.active());
    // what the transport was doing at each step, for a failure's message
    let mut trace = Vec::new();
    let mut note = |d: &mut Driver, at: &str| {
        let a = d.app();
        trace.push(format!(
            "{at}: {:.3} s playing {} held {} cuts {}",
            a.session.playhead().seconds(),
            a.playback.playing,
            a.session.mcrec.held(),
            a.session.mcrec.cuts.len()
        ));
    };
    d.until("playhead past 0.3 s", |d| d.app().session.playhead() > FrameRate::FPS_24.tick_of(7));
    note(&mut d, "key 2");
    d.ok("ui.key", json!({"key": "2"}));
    d.frames(2);
    d.until("playhead past 0.8 s", |d| d.app().session.playhead() > FrameRate::FPS_24.tick_of(19));
    note(&mut d, "key 4");
    d.ok("ui.key", json!({"key": "4"}));
    note(&mut d, "key 4 answered");
    d.frames(4);
    d.snapshot("multicam-recording");
    d.until("playhead past 1.2 s", |d| d.app().session.playhead() > FrameRate::FPS_24.tick_of(29));
    note(&mut d, "stop");
    d.ok("ui.playback", json!({"action": "stop"}));
    d.frames(2);
    assert!(!d.app().session.mcrec.active());
    let v = d.angles(false);
    assert_eq!(&v[..3], [0, 1, 3], "{v:?}");
    assert_eq!(d.angles(true)[..3], [0, 1, 3], "audio followed the recording");
    let steps: Vec<String> = d.app().session.history.undo.iter().skip(undo_before).map(|u| u.0.clone()).collect();
    assert_eq!(d.app().session.history.undo.len(), undo_before + 1, "one undo step per pass: {steps:?}, {trace:?}");
    d.frames(4);
    d.snapshot("multicam-after-recording");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.angles(false), [0]);
}

/// A multi-camera clip on the timeline leads with its angle and names that angle's camera, as production labelled it
/// (`[MC1] Cam A.mov`), not the source sequence's own name.
#[test]
fn a_multicam_clip_is_labelled_by_its_angle_and_camera() {
    let (s, items) = session();
    let mut d = Driver::new(s);
    d.exec("project.select", json!({"items": items}));
    d.ok("ui.menu.invoke", json!({"id": "clip.createMulticam"}));
    d.frames(3);
    d.click("mcam.method.in");
    d.click("mcam.ok");
    assert!(d.ids("mcam.ok").is_empty(), "dialog closed: {}", d.app().ui.status);
    let src = d.app().session.state.project_selection[0];
    d.exec("source.open", json!({"item": src.0}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.exec("source.overwrite", json!({}));
    d.frames(4);
    let texts: Vec<String> = crate::support::painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect();
    assert!(texts.iter().any(|t| t.starts_with("[MC1]") && t.contains("Cam A.mov")), "the clip is labelled by angle and camera: {texts:?}");
}

#[test]
fn replacing_a_multicam_audio_fade_across_picture_cuts_keeps_its_span() {
    let (s, items) = session();
    let mut d = super::timeline_transition_move_ui::zoomed(s);
    d.exec("clip.createMulticam", json!({"items":items,"method":"in","audio":"switch"}));
    let src = d.app().session.state.project_selection[0];
    d.exec("source.open", json!({"item":src.0}));
    d.exec("source.overwrite", json!({}));
    let clip = d.sequence().audio_tracks[0].items[0].id;
    for edge in ["in", "out"] {
        d.exec("sequence.applyAudioTransition", json!({"clip":clip.0,"edge":edge,"frames":40,"effect":"constant_power"}));
    }
    d.exec("multicam.audioFollowsVideo", json!({"enabled":true}));
    d.exec("multicam.recordStart", json!({"frame":0}));
    for (frame, camera) in [(12, 2), (24, 3), (84, 1)] {
        d.exec("multicam.cut", json!({"frame":frame,"camera":camera,"videoOnly":true}));
    }
    d.exec("multicam.recordStop", json!({"frame":96}));
    d.app().set_workspace("Effects");
    d.app().ui.effects_search = "Constant Gain".to_string();
    d.frames(2);
    let audio = &d.sequence().audio_tracks[0];
    let before = d.app().session.project.to_json();
    assert_eq!(audio.transitions.len(), 2);
    for (index, fraction) in [(0, 0.5), (1, 0.5), (0, 0.1)] {
        let fade = &audio.transitions[index];
        let strip = d.rect(&format!("timeline.transition.{}", fade.id.0));
        // Both midpoints are on non-anchor pieces. Also drop near the start on the anchor.
        let target = egui::pos2(strip.left() + fraction * strip.width(), strip.center().y);
        let from = d.rect("effects.item.constant_gain").center();
        d.pointer(from, Some(true));
        d.pointer(from + egui::vec2(0.0, 10.0), None);
        d.pointer(target, None);
        let preview = d.find_element("timeline.transitionDropPreview").unwrap();
        let [left, _, width, _] = crate::support::rect_of(&preview);
        assert!((left as f32 - strip.left()).abs() < 1.0 && (width as f32 - strip.width()).abs() < 1.0);
        d.pointer(target, Some(false));
        d.frames(1);
        let mut expected = audio.transitions.clone();
        expected[index].effect = filmcraft_project::find_effect("constant_gain").unwrap().instance();
        assert_eq!(d.sequence().audio_tracks[0].transitions, expected);
        d.exec("edit.undo", json!({}));
        assert_eq!(d.app().session.project.to_json(), before);
    }
}

/// The record button ends both recordings; what is wrong with the voice-over take is what the status bar says.
#[test]
fn a_silent_voice_over_is_still_named_when_camera_cuts_end_with_it() {
    use filmcraft_engine::voiceover::{Synthetic, SyntheticInput};
    let (s, items) = session();
    let mut d = Driver::new(s);
    d.exec("clip.createMulticam", json!({"items": items, "method": "in"}));
    let src = d.app().session.state.project_selection[0];
    d.exec("source.open", json!({"item": src.0}));
    d.exec("source.overwrite", json!({}));
    let takes = tempfile::tempdir().unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": takes.path().to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0}));
    d.app().session.voiceover.input = Some(Box::new(SyntheticInput::new(Synthetic::Buffer(vec![vec![0.0]]))));
    d.exec("playhead.set", json!({"frame": 0}));
    filmcraft_ui_egui::panels::voiceover::toggle(d.app(), None).unwrap();
    d.exec("multicam.recordStart", json!({"frame": 0}));
    d.exec("multicam.cut", json!({"frame": 12, "camera": 2}));
    d.exec("playhead.set", json!({"frame": 48}));
    assert!(d.app().playback.playing && d.app().session.mcrec.active());
    let ended = filmcraft_ui_egui::panels::voiceover::toggle(d.app(), None).unwrap();
    assert_eq!(ended["inputProblem"]["kind"], "silent", "{ended}");
    assert!(!d.app().session.mcrec.active() && d.app().session.active_sequence().unwrap().video_tracks[0].items.len() > 1, "the camera cut is recorded");
    let status = &d.app().ui.status;
    assert!(status.contains("not muted"), "{status}");
}

/// The same when playback ends by itself. The camera pass could stay open a little longer then, but ends with the take,
/// and what is wrong with a take is said of that one only.
#[test]
fn a_silent_voice_over_is_still_named_when_play_in_to_out_ends() {
    use filmcraft_engine::voiceover::{Synthetic, SyntheticInput};
    let (s, items) = session();
    let mut d = Driver::new(s);
    d.exec("clip.createMulticam", json!({"items": items, "method": "in"}));
    let src = d.app().session.state.project_selection[0];
    d.exec("source.open", json!({"item": src.0}));
    d.exec("source.overwrite", json!({}));
    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView"}));
    let takes = tempfile::tempdir().unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": takes.path().to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0}));
    for key in ["playback.prerollSeconds", "playback.postrollSeconds"] {
        d.exec("prefs.set", json!({"key": key, "value": 0.0}));
    }
    let cut = d.app().session.state.active_sequence.unwrap().0;
    d.app().audio = Some(super::playback_clock_ui::stepped_audio(2_000)); // one 24 fps frame per poll
    for (level, silent) in [(0.0, true), (0.5, false)] {
        d.exec("project.setMarks", json!({"item": cut, "in": 0, "out": FrameRate::FPS_24.tick_of(23).0}));
        d.exec("playhead.set", json!({"frame": 0}));
        d.app().session.voiceover.input = Some(Box::new(SyntheticInput::new(Synthetic::Buffer(vec![vec![level]]))));
        d.exec("audio.voiceover.start", json!({}));
        d.ok("ui.menu.invoke", json!({"id": "playback.inToOutPreroll", "params": {"monitor": "program"}}));
        d.until("recording", |d| d.app().session.mcrec.active());
        d.until("playhead past 0.3 s", |d| d.app().session.playhead() > FrameRate::FPS_24.tick_of(7));
        d.ok("ui.key", json!({"key": "2"}));
        d.until("the pass ends", |d| !d.app().session.mcrec.active());
        d.frames(4);
        assert!(!d.app().playback.playing && !d.app().session.voiceover.recording());
        assert!(d.app().session.active_sequence().unwrap().video_tracks[0].items.len() > 1, "the camera cut is recorded");
        let status = d.app().ui.status.clone();
        assert!(status.starts_with("Voice-over recorded") && status.contains("not muted") == silent, "level {level}: {status}");
        d.exec("edit.undo", json!({}));
        d.exec("edit.undo", json!({}));
    }
}

#[test]
fn a_stalled_frame_keeps_a_live_switching_pass_one_undo_step() {
    let (s, items) = session();
    let mut d = Driver::new(s);
    d.exec("clip.createMulticam", json!({"items": items, "method": "in"}));
    let src = d.app().session.state.project_selection[0];
    d.exec("source.open", json!({"item": src.0}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.exec("source.overwrite", json!({}));
    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView"}));
    d.frames(2);
    let undo_before = d.app().session.history.undo.len();
    d.app().audio = Some(super::playback_clock_ui::stepped_audio(2_000)); // one 24 fps frame per poll
    d.ok("ui.playback", json!({"action": "play"}));
    d.until("recording", |d| d.app().session.mcrec.active());
    d.until("playhead past 0.3 s", |d| d.app().session.playhead() > FrameRate::FPS_24.tick_of(7));
    d.ok("ui.key", json!({"key": "2"}));
    // camera 4 is pressed, and the next frame's clock reaches where playback stops by itself (as a
    // slow frame carries it to the end) before the key runs: a stop point at the playhead stands
    // in for the stall, whatever the load
    let (req, reply) = filmcraft_ui_egui::control::ControlRequest::new("ui.key", json!({"key": "4"}));
    d.tx.send(req).expect("control channel");
    d.frames(1);
    let a = d.app();
    assert!(a.playback.playing && a.session.mcrec.active(), "still recording when 4 is pressed");
    let stop = a.session.playhead();
    a.playback.stop_at = Some(stop);
    d.until("key answered", |_| reply.try_recv().is_ok());
    d.frames(4);
    assert!(!d.app().playback.playing, "playback stopped by itself");
    assert!(!d.app().session.mcrec.active(), "the pass ended");
    let labels: Vec<String> = d.app().session.history.undo.iter().skip(undo_before).map(|u| u.0.clone()).collect();
    assert_eq!(labels.len(), 1, "one undo step per pass: {labels:?}");
    let v = d.angles(false);
    assert_eq!(v.get(..3), Some(&[0, 1, 3][..]), "camera 2, then camera 4 at the stop: {v:?}");
    // The stop point is the end of the range played (as a postroll's end is): the late key cuts the last frame
    // played, and the first frame past the range keeps its camera.
    let late = d.app().session.active_sequence().unwrap().video_tracks[0].items.get(2).cloned().unwrap();
    assert!(late.start < stop && late.end() <= stop, "camera 4 covers the last frame before the stop at {stop:?}: {:?}..{:?}", late.start, late.end());
    d.exec("edit.undo", json!({}));
    assert_eq!(d.angles(false), [0], "one undo takes the whole pass back");
}

#[test]
fn synchronize_and_merge_dialogs() {
    let (s, items) = session();
    let mut d = Driver::new(s);
    // two cameras on V1 and V2 at different times
    d.exec("source.open", json!({"item": items[0]}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.exec("source.overwrite", json!({}));
    d.exec("timeline.setTargeting", json!({"track": "V2", "sourcePatch": true}));
    d.exec("timeline.setTargeting", json!({"track": "A2", "sourcePatch": true}));
    d.exec("source.open", json!({"item": items[1]}));
    d.exec("playhead.set", json!({"frame": 30}));
    d.exec("source.overwrite", json!({}));
    assert_eq!(d.app().session.active_sequence().unwrap().video_tracks[1].items.len(), 1);
    let all: Vec<u64> = d.app().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    d.exec("timeline.select", json!({"clips": all}));
    let r = d.ok("ui.menu.invoke", json!({"id": "clip.synchronize"}));
    assert_eq!(r, json!({"dialog": "synchronize"}), "the reply names the dialog as it always has");
    d.frames(3);
    assert!(!d.ids("sync.ok").is_empty());
    // the selection changing under the open form does not change what it synchronizes
    d.exec("timeline.select", json!({"clips": []}));
    d.click("sync.method.in");
    d.snapshot("multicam-sync-dialog");
    d.click("sync.ok");
    assert!(d.ids("sync.ok").is_empty(), "{}", d.app().ui.status);
    let q = d.app().session.active_sequence().unwrap().clone();
    assert_eq!(q.video_tracks[0].items[0].start, q.video_tracks[1].items[0].start, "In points aligned");
    // Merge Clips needs audio clips: the dialog explains what is wrong
    d.exec("project.select", json!({"items": [items[0], items[1]]}));
    d.ok("ui.menu.invoke", json!({"id": "clip.mergeClips"}));
    d.frames(3);
    assert!(!d.ids("merge.removeVideoAudio").is_empty());
    d.snapshot("multicam-merge-dialog");
    d.click("merge.ok");
    // the refusal keeps the dialog open
    assert!(!d.ids("merge.ok").is_empty());
    d.click("merge.cancel");
    assert!(d.ids("merge.ok").is_empty());
}

/// White noise from a fixed seed, `n` samples.
fn noise(n: usize, seed: u64) -> Vec<f32> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.6
        })
        .collect()
}

/// Synchronize by audio with a clip whose sound matches nothing: the status says how many clips
/// it left in place, not only how many groups it synchronized.
#[test]
fn synchronize_says_how_many_clips_it_left_in_place() {
    let dir = tmp_dir("multicam-sync-skipped");
    let files: Vec<PathBuf> = [("rec.wav", noise(480_000, 7)), ("music.wav", noise(240_000, 99))]
        .into_iter()
        .map(|(name, samples)| {
            let path = dir.join(name);
            std::fs::write(&path, filmcraft_media::wav::write_wav16(&samples, 1, 48_000)).unwrap();
            path
        })
        .collect();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("Cut", SequenceSettings { frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 2, None);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    let mut d = Driver::new(s);
    for (i, item) in items.into_iter().enumerate() {
        d.exec("timeline.setTargeting", json!({"track": format!("A{}", i + 1), "sourcePatch": true}));
        d.exec("source.open", json!({"item": item}));
        d.exec("playhead.set", json!({"frame": 24 * i}));
        d.exec("source.overwrite", json!({}));
    }
    let all: Vec<u64> = d.app().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    assert_eq!(all.len(), 2, "one clip on A1, one on A2");
    d.exec("timeline.select", json!({"clips": all}));
    d.ok("ui.menu.invoke", json!({"id": "clip.synchronize"}));
    d.frames(3);
    d.click("sync.ok");
    assert!(d.ids("sync.ok").is_empty(), "{}", d.app().ui.status);
    assert!(d.app().ui.status.contains("1 clip(s) left in place"), "{}", d.app().ui.status);
}

/// 20 colour-matte cameras in a multi-camera source sequence, edited into "Cut".
fn many_angle_session() -> (Session, u64) {
    let (mut s, _) = session_empty();
    let mut items = Vec::new();
    for k in 0..20u32 {
        let hex = format!("#{:02x}{:02x}80", k * 12, 250 - k * 12);
        let r = s.execute("file.newColorMatte", json!({"color": hex, "seconds": 4.0, "width": W, "height": H, "name": format!("Cam {}", k + 1)})).unwrap();
        items.push(r["item"].as_u64().unwrap());
    }
    s.execute("project.select", json!({"items": items})).unwrap();
    let src = s.execute("clip.createMulticam", json!({"items": items, "method": "in"})).unwrap()["sequence"].as_u64().unwrap();
    s.execute("source.open", json!({"item": src})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 12})).unwrap();
    (s, src)
}

/// A session with the empty sequence "Cut" and nothing imported.
fn session_empty() -> (Session, ()) {
    let mut s = Session::default();
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("Cut", SequenceSettings { width: W, height: H, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    (s, ())
}

#[test]
fn multicam_view_pages_beyond_sixteen_angles_and_edit_cameras() {
    let (s, src) = many_angle_session();
    let mut d = Driver::new(s);
    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView"}));
    d.frames(3);
    // page 1: cameras 1–16 and the page arrows
    let mut angles = d.ids("program.multicam.angle.");
    angles.sort_by_key(|a| a.rsplit('.').next().unwrap().parse::<u32>().unwrap());
    assert_eq!(angles.len(), 16, "{angles:?}");
    assert_eq!(angles.last().map(String::as_str), Some("program.multicam.angle.16"));
    assert!(!d.ids("program.multicam.pageNext").is_empty() && !d.ids("program.multicam.pagePrev").is_empty());
    d.until("grid frame", |d| d.app().frames.queue_len() == 0);
    d.frames(4);
    d.snapshot("multicam-paged-1");
    // page 2: cameras 17–20; clicking one switches to it
    d.click("program.multicam.pageNext");
    assert_eq!(d.app().session.state.multicam_view.page, 1);
    let angles = d.ids("program.multicam.angle.");
    assert_eq!(angles.len(), 4, "{angles:?}");
    d.click("program.multicam.angle.18");
    assert_eq!(d.angles(false), [17]);
    // the 3 key picks the third camera of the shown page (camera 19)
    d.ok("ui.key", json!({"key": "3"}));
    d.frames(3);
    assert_eq!(d.angles(false), [18]);
    d.until("grid frame", |d| d.app().frames.queue_len() == 0);
    d.frames(4);
    d.snapshot("multicam-paged-2");
    d.click("program.multicam.pagePrev");
    assert_eq!(d.app().session.state.multicam_view.page, 0);
    // a 3×3 layout: 9 angles per page, three pages
    d.exec("multicam.gridLayout", json!({"layout": "3x3"}));
    d.frames(2);
    assert_eq!(d.ids("program.multicam.angle.").len(), 9);
    // without the preview monitor the grid fills the monitor (no program picture)
    let width = |d: &mut Driver, id: &str| {
        d.ok("ui.elements", json!({"prefix": id}))
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .and_then(|item| item["rect"][2].as_f64())
            .unwrap_or(0.0)
    };
    let (grid_w, pic_w) = (width(&mut d, "program.multicam"), width(&mut d, "program.picture"));
    assert!(grid_w > 0.0 && pic_w > 0.0);
    d.exec("multicam.showPreviewMonitor", json!({"enabled": false}));
    d.frames(3);
    let (grid_w2, pic_w2) = (width(&mut d, "program.multicam"), width(&mut d, "program.picture"));
    assert!(grid_w2 > grid_w * 1.8 && pic_w2 == 0.0, "grid {grid_w} → {grid_w2}, picture {pic_w} → {pic_w2}");
    d.snapshot("multicam-grid-only");
    d.exec("multicam.showPreviewMonitor", json!({"enabled": true}));
    // Edit Cameras: a thumbnail per camera; hide camera 2
    d.ok("ui.menu.invoke", json!({"id": "multicam.editCamerasDialog"}));
    d.frames(3);
    assert!(!d.ids("editCameras.ok").is_empty());
    assert_eq!(d.ids("editCameras.thumb.").len(), 20);
    d.until("thumbnails", |d| d.app().frames.queue_len() == 0);
    d.frames(4);
    d.snapshot("multicam-edit-cameras");
    d.click("editCameras.enabled.1");
    d.click("editCameras.ok");
    assert!(d.ids("editCameras.ok").is_empty());
    let mc = d.app().session.project.sequence(filmcraft_engine::project::ItemId(src)).unwrap().multicam.clone().unwrap();
    assert!(!mc.cameras[1].enabled);
    assert_eq!(d.exec("multicam.grid", json!({}))["angles"], 19);
}

/// #4642: Clip ▸ Multi-Camera ▸ Enable shows whether the selected nested sequence clip is a
/// multi-camera clip, so choosing it visibly turns multi-camera on or off.
#[test]
fn multicam_enable_menu_item_shows_its_checkmark() {
    let (mut s, _) = session_empty();
    let mut items = Vec::new();
    for (k, hex) in ["#ff0000", "#0000ff"].iter().enumerate() {
        let r = s.execute("file.newColorMatte", json!({"color": hex, "seconds": 4.0, "width": W, "height": H, "name": format!("Cam {}", k + 1)})).unwrap();
        items.push(r["item"].as_u64().unwrap());
    }
    let mut p = (*s.project).clone();
    let seq = s.state.active_sequence.unwrap();
    let dur = FrameRate::FPS_24.tick_of(96);
    for (k, it) in items.iter().enumerate() {
        let v = p
            .make_track_item(filmcraft_engine::project::ItemId(*it), TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, dur), FrameRate::FPS_24)
            .unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[k].items.push(v);
    }
    s.project = Arc::new(p);
    let ids: Vec<u64> = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).map(|i| i.id.0).collect();
    s.execute("timeline.select", json!({"clips": ids})).unwrap();
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    let nest = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).find(|i| s.project.sequence(i.item).is_some()).map(|i| i.id).unwrap();
    s.execute("timeline.select", json!({"clips": [nest.0]})).unwrap();
    let mut d = Driver::new(s);
    let checked = |d: &mut Driver| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == "clip.multicamEnable").expect("Enable in the menus")["checked"].clone()
    };
    assert_eq!(checked(&mut d), false, "a plain nest is not multi-camera yet");
    d.ok("ui.menu.invoke", json!({"id": "clip.multicamEnable"}));
    d.frames(2);
    assert!(d.app().session.active_sequence().unwrap().find_item(nest).unwrap().1.multicam.is_some_and(|m| m.enabled));
    assert_eq!(checked(&mut d), true, "Enable shows its checkmark once chosen");
    d.ok("ui.menu.invoke", json!({"id": "clip.multicamEnable"}));
    d.frames(2);
    assert_eq!(checked(&mut d), false, "choosing it again turns multi-camera off");
}

/// #1362: with nothing selected in the Project panel, Create Multi-Camera Source Sequence works on
/// the clips selected in the Timeline.
#[test]
fn create_multicam_from_clips_selected_in_the_timeline() {
    let (s, items) = session();
    let mut d = Driver::new(s);
    for (k, item) in items.iter().enumerate() {
        d.exec("source.open", json!({"item": item}));
        d.exec("playhead.set", json!({"frame": k as i64 * 96}));
        d.exec("source.overwrite", json!({}));
    }
    let clips: Vec<u64> = d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id.0).collect();
    assert_eq!(clips.len(), 4);
    d.exec("project.select", json!({"items": []}));
    d.exec("timeline.select", json!({"clips": clips}));
    d.ok("ui.menu.invoke", json!({"id": "clip.createMulticam"}));
    d.frames(3);
    assert!(!d.ids("mcam.ok").is_empty(), "the selection opened the form");
    d.exec("timeline.select", json!({"clips": []}));
    d.click("mcam.method.in");
    d.click("mcam.ok");
    assert!(d.ids("mcam.ok").is_empty(), "dialog closed: {}", d.app().ui.status);
    let src = d.app().session.state.project_selection[0];
    assert_eq!(d.app().session.project.sequence(src).unwrap().multicam.clone().unwrap().cameras.len(), 4);
}
