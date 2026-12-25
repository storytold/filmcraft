//! The wrench menu's Show Video Names / Show Audio Names hide the name of the clips on video or on
//! audio tracks, and how a disabled clip looks.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the disabled clips are also rendered with wgpu and written there.

use crate::support::{Drive, Launch, builder, demo_session, driver, egui_rect, painted_rects, save_shot, with_shots};
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

/// Every text drawn in the last frame.
fn texts(d: &Driver) -> Vec<String> {
    d.harness
        .output()
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::epaint::Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_name_toggles_hide_the_clip_names_of_video_or_audio_tracks() {
    let mut d = Driver::demo();
    // the demo's linked clips share a name: give the audio one its own, so each toggle is seen alone
    let (video, audio_clip) = {
        let q = d.harness.state().session.active_sequence().unwrap();
        (q.video_tracks[0].items[0].name.clone(), q.audio_tracks[0].items[0].id)
    };
    let audio = "Ambience take";
    d.ok("engine.execute", json!({"command": "clip.rename", "params": {"clip": audio_clip.0, "name": audio}}));
    d.frames(3);
    let shows = |d: &Driver, name: &str| texts(d).iter().any(|t| t.contains(name));
    assert!(shows(&d, &video), "the video clip's name is drawn by default");
    assert!(shows(&d, audio), "so is the audio clip's");
    d.ok("ui.set", json!({"timeline": {"showVideoNames": false}}));
    d.frames(3);
    assert!(!shows(&d, &video), "Show Video Names off hides the video clip names");
    assert!(shows(&d, audio), "and leaves the audio names");
    d.ok("ui.set", json!({"timeline": {"showVideoNames": true, "showAudioNames": false}}));
    d.frames(3);
    assert!(shows(&d, &video));
    assert!(!shows(&d, audio), "Show Audio Names off hides the audio clip names");
}

/// A hidden name keeps the speed of a retimed clip, which nothing else on the clip shows.
#[test]
fn a_hidden_name_keeps_the_speed_label() {
    let mut d = Driver::demo();
    let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.ok("engine.execute", json!({"command": "clip.speedDuration", "params": {"clips": [clip.0], "speed": 50.0}}));
    d.ok("ui.set", json!({"timeline": {"showVideoNames": false}}));
    d.frames(3);
    assert!(texts(&d).iter().any(|t| t.contains("[50%]")), "the speed is still drawn: {:?}", texts(&d));
}

/// The Timeline panel's own menu has the same two toggles, each with an automation id.
#[test]
fn the_timeline_panel_menu_has_the_name_toggles() {
    let mut d = Driver::demo();
    for (id, video) in [("panel.menu.Timeline.videoNames", true), ("panel.menu.Timeline.audioNames", false)] {
        d.ok("ui.click", json!({"id": "panel.menu.Timeline"}));
        d.ok("ui.click", json!({"id": id}));
        let v = &d.harness.state().ui.timeline;
        assert!(!(if video { v.show_video_names } else { v.show_audio_names }), "{id} turns its names off");
        d.ok("ui.click", json!({"id": "panel.menu.Timeline"}));
        d.ok("ui.click", json!({"id": id}));
        let v = &d.harness.state().ui.timeline;
        assert!(if video { v.show_video_names } else { v.show_audio_names }, "{id} turns them on again");
        d.frames(2);
    }
}

/// A disabled clip stays a solid block in a darker shade of its label colour, so it reads as a clip that is off and not
/// as a hole in the track.
#[test]
fn a_disabled_clip_is_a_solid_darker_block_of_its_label_colour() {
    let mut d = Driver::open(demo_session(), with_shots(builder()));
    d.frames(3);
    let (video, audio) = {
        let q = d.harness.state().session.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id.0, q.audio_tracks[0].items[0].id.0)
    };
    // the colour the clip's block ends up with: the last solid fill over its whole body
    let block = |d: &mut Driver, clip: u64| {
        let body = egui_rect(d.element_rect(&format!("timeline.clip.{clip}")).expect("the clip shows"));
        let covers = |r: egui::Rect| r.expand(1.5).contains_rect(body);
        painted_rects(&d.harness).into_iter().rfind(|(r, clip)| r.fill.is_opaque() && covers(r.rect.intersect(*clip))).expect("the clip has a fill").0.fill
    };
    let before = [video, audio].map(|clip| block(&mut d, clip));
    save_shot(&mut d, 10, "clips-enabled.png");
    d.ok("engine.execute", json!({"command": "clip.enable", "params": {"clips": [video, audio]}}));
    d.frames(3);
    save_shot(&mut d, 10, "clips-disabled.png");
    for (clip, on) in [video, audio].into_iter().zip(before) {
        let off = block(&mut d, clip);
        let sum = |c: egui::Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
        assert!(sum(off) < sum(on), "darker: {on:?} -> {off:?}");
        let order = |c: egui::Color32| (c.r().cmp(&c.g()), c.g().cmp(&c.b()));
        assert_eq!(order(off), order(on), "the same hue: {on:?} -> {off:?}");
    }
    d.ok("engine.execute", json!({"command": "clip.enable", "params": {"clips": [video, audio]}}));
    d.frames(3);
    assert_eq!([video, audio].map(|clip| block(&mut d, clip)), before, "enabled again, as before");
}
