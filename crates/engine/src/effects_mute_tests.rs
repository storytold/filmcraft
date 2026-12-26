use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;

/// The demo project with the playhead in the middle of its graded shot, and that shot.
fn graded_shot() -> (Session, ClipId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let shot = s.active_sequence().unwrap().video_tracks[0].items.iter().find(|clip| clip.effect("lumetri").is_some()).unwrap().clone();
    s.set_playhead(Tick(shot.start.0 + shot.duration.0 / 2));
    (s, shot.id)
}

fn picture(s: &Session) -> Vec<u8> {
    s.render_program(0.25).unwrap().over_black_rgba8()
}

fn mute(s: &mut Session, on: bool) {
    assert_eq!(s.execute("effects.muteAll", json!({"on": on})).unwrap(), json!({"muted": on}));
}

/// The picture of a copy of the session whose graded shot really has no grade.
fn picture_without_grade(shot: ClipId) -> Vec<u8> {
    let (mut s, _) = graded_shot();
    let grade = s.active_sequence().unwrap().find_item(shot).unwrap().1.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    s.execute("effects.remove", json!({"clip": shot.0, "index": grade})).unwrap();
    picture(&s)
}

#[test]
fn muted_effects_leave_the_monitor_picture_and_nothing_else() {
    let (mut s, shot) = graded_shot();
    let graded = picture(&s);
    let project = s.project.clone();
    let (revision, steps, dirty) = (s.revision, s.history.undo.len(), s.is_dirty());
    mute(&mut s, true);
    assert_ne!(picture(&s), graded);
    assert_eq!(picture(&s), picture_without_grade(shot));
    assert!(std::sync::Arc::ptr_eq(&s.project, &project), "the clips keep their effects");
    assert_eq!((s.revision, s.history.undo.len(), s.is_dirty()), (revision, steps, dirty), "muting is not an edit");
    mute(&mut s, false);
    assert_eq!(picture(&s), graded);
}

#[test]
fn the_switch_flips_without_a_value_and_starts_off() {
    let (mut s, _) = graded_shot();
    assert!(!s.effects_muted());
    for muted in [true, false] {
        assert_eq!(s.execute("effects.muteAll", json!({})).unwrap(), json!({"muted": muted}));
        assert_eq!(s.effects_muted(), muted);
    }
}

#[test]
fn edits_and_undo_show_while_effects_are_muted() {
    let (mut s, shot) = graded_shot();
    mute(&mut s, true);
    let before = picture(&s);
    s.execute("effects.setParam", json!({"clip": shot.0, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_ne!(picture(&s), before, "Motion is not muted");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(picture(&s), before);
    assert!(s.effects_muted(), "undo leaves the switch alone");
}

#[test]
fn effects_in_a_nest_and_on_an_adjustment_layer_are_muted() {
    let (mut s, shot) = graded_shot();
    let plain = picture_without_grade(shot);
    s.execute("timeline.select", json!({"clips": [shot.0]})).unwrap();
    s.execute("clip.nest", json!({})).unwrap();
    assert_ne!(picture(&s), plain);
    let layer = s.execute("file.newAdjustmentLayer", json!({"seconds": 60})).unwrap()["item"].clone();
    let sequence = s.state.active_sequence.unwrap();
    let rate = s.sequence_rate();
    let layer = filmcraft_project::ItemId(layer.as_u64().unwrap());
    s.edit("Add layer", |project, _| {
        let range = filmcraft_time::TimeRange::new(Tick::ZERO, rate.tick_of(60 * 24));
        let mut clip = project.make_track_item(layer, filmcraft_project::TrackKind::Video, Tick::ZERO, range, rate).unwrap();
        clip.effects.push(crate::presets::effect_instance("invert"));
        project.sequence_mut(sequence).unwrap().video_tracks.last_mut().unwrap().items = vec![clip];
        Ok(())
    })
    .unwrap();
    let with_layer = picture(&s);
    mute(&mut s, true);
    assert_ne!(picture(&s), with_layer);
    assert_eq!(s.monitor_project().sequences().map(standard_effects).sum::<usize>(), 0);
}

fn standard_effects(item: &filmcraft_project::ProjectItem) -> usize {
    let filmcraft_project::ItemKind::Sequence(sequence) = &item.kind else { return 0 };
    sequence.video_tracks.iter().flat_map(|track| &track.items).filter(|clip| clip.has_standard_effects()).count()
}

#[test]
fn an_exported_frame_keeps_muted_effects() {
    let (mut s, _) = graded_shot();
    let dir = crate::media_test_util::tmp_dir("effects-mute");
    let export = |s: &mut Session, name: &str| {
        let path = dir.join(name);
        s.execute("file.exportFrame", json!({"target": "program", "path": path})).unwrap();
        std::fs::read(path).unwrap()
    };
    let graded = export(&mut s, "graded.png");
    mute(&mut s, true);
    assert_eq!(export(&mut s, "muted.png"), graded);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sequences_without_effects_are_not_copied() {
    let (mut s, _) = graded_shot();
    let empty = s.execute("file.newSequence", json!({"name": "Empty"})).unwrap()["sequence"].clone();
    let id = empty.as_u64().map_or_else(|| s.state.active_sequence.unwrap(), filmcraft_project::ItemId);
    mute(&mut s, true);
    let shared = |project: &filmcraft_project::Project| match &project.item(id).unwrap().kind {
        filmcraft_project::ItemKind::Sequence(sequence) => std::sync::Arc::as_ptr(sequence),
        _ => panic!("a sequence"),
    };
    assert_eq!(shared(&s.monitor_project()), shared(&s.project));
}

/// A dynamic trim changes the project without a new revision when it returns to where it began.
#[test]
fn the_muted_picture_follows_the_project_itself() {
    let (mut s, shot) = graded_shot();
    mute(&mut s, true);
    let (before, project) = (picture(&s), s.project.clone());
    s.execute("effects.setParam", json!({"clip": shot.0, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_ne!(picture(&s), before);
    s.project = project;
    assert_eq!(picture(&s), before);
}

#[test]
fn inspect_and_scopes_say_that_effects_are_muted() {
    let (mut s, _) = graded_shot();
    for muted in [false, true] {
        mute(&mut s, muted);
        for command in ["sequence.inspect", "scopes.read"] {
            assert_eq!(s.execute(command, json!({})).unwrap()["effectsMuted"], json!(muted), "{command}");
        }
    }
}
