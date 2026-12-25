//! Effects dragged from the Effects panel onto a Timeline clip on a locked track, or with its linked sound on one.

use crate::support::{Drive, Launch, driver};
use filmcraft_project::ClipId;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// How many times `effect` is on clip `id`.
    fn count(&mut self, id: u64, effect: &str) -> usize {
        let seq = self.app().session.active_sequence().expect("a sequence");
        seq.find_item(ClipId(id)).expect("the clip").1.effects.iter().filter(|e| e.effect == effect).count()
    }

    /// Drags the Effects panel row of `effect` onto the visible middle of clip `id` and lets go.
    fn drop_on(&mut self, effect: &str, id: u64) {
        self.frames(2);
        let row = format!("effects.item.{effect}");
        self.expect_rect(&row);
        let clip = self.expect_rect(&format!("timeline.clip.{id}"));
        let lane = self.expect_rect("timeline.tracks");
        let (left, right) = (clip[0].max(lane[0]), (clip[0] + clip[2]).min(lane[0] + lane[2]));
        assert!(left < right, "clip {id} is in view");
        let to = json!({"x": (left + right) / 2.0, "y": clip[1] + clip[3] / 2.0});
        self.ok("ui.drag", json!({"from": {"id": row}, "to": to, "steps": 8}));
        self.frames(3);
    }
}

/// An effect dragged onto a clip of a locked track is refused, as a dropped transition already
/// is: no effect lands, nothing becomes selected and no undo step is added. Unlocked, the same
/// drag puts the effect on that clip.
#[test]
fn an_effect_dropped_on_a_locked_clip_changes_nothing() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let first = |track: usize| seq["video"][track]["items"].as_array().and_then(|items| items.first()).and_then(|c| c["clip"].as_u64());
    let (Some(clip), Some(other)) = (first(0), first(1)) else { panic!("V1 and V2 hold clips: {seq}") };
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"effectsSearch": "Gaussian Blur"}));
    d.exec("timeline.select", json!({"clips": [other]}));
    d.exec("timeline.setTrack", json!({"track": "V1", "locked": true}));
    let selected = d.app().session.state.selection.clone();
    let undo = d.app().session.history.undo.len();
    let project = d.app().session.project.clone();

    d.drop_on("gaussian_blur", clip);
    assert_eq!(d.count(clip, "gaussian_blur"), 0, "a locked clip takes no effect");
    assert!(*d.app().session.project == *project, "the drop changed the project");
    assert_eq!(d.app().session.state.selection, selected, "a refused drop selects nothing");
    assert_eq!(d.app().session.history.undo.len(), undo, "a refused drop adds no undo step");

    // unlocked, the same drag lands
    d.exec("timeline.setTrack", json!({"track": "V1", "locked": false}));
    d.drop_on("gaussian_blur", clip);
    assert_eq!(d.count(clip, "gaussian_blur"), 1, "the unlocked clip takes the effect");
}

/// The first picture on V1 with sound linked to it, that sound, and its track ("A1").
fn linked_pair(d: &mut Driver) -> (u64, u64, String) {
    let seq = d.app().session.active_sequence().expect("a sequence");
    let pairs = seq.video_tracks[0].items.iter().filter(|v| v.link.is_some()).find_map(|v| {
        let sound = |t: &filmcraft_project::Track| t.items.iter().find(|a| a.link == v.link).map(|a| a.id.0);
        seq.audio_tracks.iter().enumerate().find_map(|(k, t)| Some((v.id.0, sound(t)?, format!("A{}", k + 1))))
    });
    pairs.expect("V1 holds a picture with linked sound")
}

/// An audio effect dropped on a picture goes on its linked sound, so a locked picture track does not stop it: the sound
/// is not locked.
#[test]
fn an_audio_effect_dropped_on_a_locked_picture_goes_on_its_unlocked_sound() {
    let mut d = Driver::demo();
    let (picture, sound, _) = linked_pair(&mut d);
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"effectsSearch": "Parametric Equalizer"}));
    d.exec("timeline.setTrack", json!({"track": "V1", "locked": true}));
    d.drop_on("parametric_eq", picture);
    assert_eq!(d.count(sound, "parametric_eq"), 1, "the linked sound takes the effect");
    assert_eq!(d.count(picture, "parametric_eq"), 0, "the locked picture stays as it is");
}

/// The other way round: the picture is open but its sound, the clip an audio effect would change, is locked.
#[test]
fn an_audio_effect_dropped_on_a_picture_with_locked_sound_changes_nothing() {
    let mut d = Driver::demo();
    let (picture, _, track) = linked_pair(&mut d);
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"effectsSearch": "Parametric Equalizer"}));
    d.exec("timeline.setTrack", json!({"track": track, "locked": true}));
    let (project, status) = (d.app().session.project.clone(), d.app().ui.status.clone());
    d.drop_on("parametric_eq", picture);
    assert!(*d.app().session.project == *project, "the drop changed the project");
    assert_eq!(d.app().ui.status, status, "the Timeline takes no such drop, so nothing is tried and refused");
}
