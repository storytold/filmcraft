//! #2874: `history.list` with `details` tells which command made each step and which clips and items it changed, with
//! the old and new values, so an agent can explain what the person changed by hand.

use filmcraft_project::{ItemId, Sequence, TrackItem};
use filmcraft_time::FrameRate;
use serde_json::{Value, json};

use crate::Session;
use crate::history_details::keep_the_most_telling;

/// The demo project with an empty history.
fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.history.clear();
    s
}

fn active(s: &Session) -> (ItemId, &Sequence) {
    let id = s.state.active_sequence.unwrap();
    (id, s.project.sequence(id).unwrap())
}

/// The last clip of the first video track.
fn last_clip(s: &Session) -> TrackItem {
    active(s).1.video_tracks[0].items.last().unwrap().clone()
}

fn details(s: &mut Session) -> Value {
    s.execute("history.list", json!({"details": true})).unwrap()
}

/// The newest undo step.
fn newest(s: &mut Session) -> Value {
    details(s)["undo"].as_array().unwrap().last().unwrap().clone()
}

/// What the newest undo step says about `clip`.
fn change_of(step: &Value, clip: &TrackItem) -> Value {
    step["changes"].as_array().unwrap().iter().find(|c| c["clip"] == clip.id.0).unwrap_or_else(|| panic!("no change of the clip in {step}")).clone()
}

#[test]
fn a_trim_names_the_clip_and_its_old_and_new_length() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("timeline.trim", json!({"clip": clip.id.0, "edge": "out", "mode": "regular", "deltaFrames": -5})).unwrap();
    let trimmed = last_clip(&s);
    let step = newest(&mut s);
    assert_eq!((step["label"].as_str(), step["command"].as_str()), (Some("Trim"), Some("timeline.trim")));
    let change = change_of(&step, &clip);
    assert_eq!(change["change"], "edited");
    assert_eq!(change["name"], json!(clip.name));
    assert_eq!(change["sequence"], active(&s).0.0);
    assert_eq!(change["track"], json!(active(&s).1.video_tracks[0].name));
    assert_eq!(change["fields"], json!({"duration": [clip.duration.0, trimmed.duration.0]}), "only what changed");
}

#[test]
fn a_move_to_another_track_gives_both_tracks_and_times() {
    let mut s = session();
    let clip = last_clip(&s);
    let end = active(&s).1.duration();
    s.execute("timeline.move", json!({"moves": [{"clip": clip.id.0, "track": "V2", "time": end.0}], "insert": false, "linked": false})).unwrap();
    let (names, ids): (Vec<_>, Vec<_>) = active(&s).1.video_tracks.iter().take(2).map(|t| (t.name.clone(), t.id.0)).unzip();
    let change = change_of(&newest(&mut s), &clip);
    assert_eq!(change["fields"], json!({"track": names, "trackId": ids, "start": [clip.start.0, end.0]}));
    assert_eq!((&change["track"], &change["trackId"]), (&json!(names[1]), &json!(ids[1])), "where the clip is now");
    // the listed values take the clip back
    let back = json!({"clip": clip.id.0, "track": change["fields"]["trackId"][0], "time": change["fields"]["start"][0]});
    s.execute("timeline.move", json!({"moves": [back], "insert": false, "linked": false})).unwrap();
    assert_eq!(last_clip(&s), clip);
}

#[test]
fn an_effect_parameter_is_named_with_its_values() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("effects.setParam", json!({"clip": clip.id.0, "effect": "motion", "param": "rotation", "value": 30.0})).unwrap();
    assert_eq!(change_of(&newest(&mut s), &clip)["fields"], json!({"effects.motion.rotation": [0.0, 30.0]}));

    let before = last_clip(&s).effects.iter().map(|e| e.effect.clone()).collect::<Vec<_>>();
    s.execute("effects.apply", json!({"clips": [clip.id.0], "effect": "gaussian_blur"})).unwrap();
    let after = last_clip(&s).effects.iter().map(|e| e.effect.clone()).collect::<Vec<_>>();
    assert_eq!(change_of(&newest(&mut s), &clip)["fields"], json!({"effects": [before, after]}));
}

/// Two effects of the same kind are told apart, and an animated parameter shows its keyframes.
#[test]
fn a_second_effect_of_a_kind_and_keyframes_are_told_apart() {
    let mut s = session();
    let clip = last_clip(&s);
    for _ in 0..2 {
        s.execute("effects.apply", json!({"clips": [clip.id.0], "effect": "gaussian_blur"})).unwrap();
    }
    let id = active(&s).0;
    s.edit("Two Parameters", |p, _| {
        let clip = p.sequence_mut(id).unwrap().video_tracks[0].items.last_mut().unwrap();
        let blur = clip.effects.iter_mut().filter(|e| e.effect == "gaussian_blur").nth(1).unwrap();
        blur.enabled = false;
        let opacity = clip.effects.iter_mut().find(|e| e.effect == "opacity").unwrap().params.get_mut("opacity").unwrap();
        opacity.keyframes.push(filmcraft_project::Keyframe::new(filmcraft_time::Tick::ZERO, opacity.value.clone()));
        Ok(())
    })
    .unwrap();
    let step = newest(&mut s);
    assert_eq!(step["command"], Value::Null, "an edit outside a command has none");
    let fields = change_of(&step, &clip)["fields"].clone();
    assert_eq!(fields["effects.gaussian_blur#2.enabled"], json!([true, false]));
    assert_eq!(fields["effects.opacity.opacity"][0], json!(100.0));
    assert_eq!(fields["effects.opacity.opacity"][1]["keyframes"].as_array().unwrap().len(), 1);
    assert_eq!(fields.as_object().unwrap().len(), 2, "{fields}");
}

#[test]
fn removed_clips_new_items_and_other_edits_are_listed() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("timeline.razor", json!({"clip": clip.id.0, "time": clip.start.0 + clip.duration.0 / 2})).unwrap();
    let cut = newest(&mut s);
    assert!(cut["changes"].as_array().unwrap().iter().any(|c| c["change"] == "added" && c["clip"] == last_clip(&s).id.0), "{cut}");

    s.execute("markers.add", json!({})).unwrap();
    let marker = newest(&mut s);
    assert_eq!(marker["changes"][0]["parts"], json!(["markers"]), "{marker}");

    s.execute("file.newBin", json!({"name": "Takes"})).unwrap();
    assert_eq!(newest(&mut s)["changes"], json!([{"change": "edited", "project": ["bins"]}]));

    let (id, name) = (active(&s).0, "Final cut");
    s.edit("Rename", |p, _| {
        p.items.get_mut(&id).unwrap().name = name.into();
        Ok(())
    })
    .unwrap();
    let renamed = newest(&mut s);
    assert_eq!(renamed["changes"][0]["item"], id.0);
    assert_eq!(renamed["changes"][0]["fields"]["name"][1], name);
}

/// Undone steps read forwards too: old is before the edit, new is after it.
#[test]
fn undone_steps_keep_their_direction_and_nothing_is_changed_by_asking() {
    let mut s = session();
    let clip = last_clip(&s);
    for frames in [-5, -3] {
        s.execute("timeline.trim", json!({"clip": clip.id.0, "edge": "out", "mode": "regular", "deltaFrames": frames})).unwrap();
    }
    let done = details(&mut s);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let (project, dirty, state) = (s.project.clone(), s.is_dirty(), json!(s.state));
    let undone = details(&mut s);
    assert_eq!(undone["undo"], json!([]));
    assert_eq!((&undone["undoSteps"], &undone["redoSteps"]), (&json!(0), &json!(2)));
    // The next step to redo is last, as in the plain list.
    let forwards = undone["redo"].as_array().unwrap().iter().rev().cloned().collect::<Vec<_>>();
    assert_eq!(json!(forwards), done["undo"]);
    assert!(std::sync::Arc::ptr_eq(&project, &s.project));
    assert_eq!((s.is_dirty(), json!(s.state)), (dirty, state));
    assert_eq!((s.history.undo.len(), s.history.redo.len()), (0, 2));
}

#[test]
fn limit_keeps_the_newest_steps_and_bad_options_are_refused() {
    let mut s = session();
    for n in 0..25 {
        s.execute("file.newBin", json!({"name": format!("Bin {n}")})).unwrap();
    }
    let all = details(&mut s);
    assert_eq!((all["undo"].as_array().unwrap().len(), &all["undoSteps"]), (20, &json!(25)));
    let two = s.execute("history.list", json!({"details": true, "limit": 2})).unwrap();
    assert_eq!(two["undo"], json!(all["undo"].as_array().unwrap()[18..]));
    for bad in [json!({"details": "yes"}), json!({"details": true, "limit": 0}), json!({"details": true, "limit": -1}), json!({"details": true, "limit": 1.5})]
    {
        assert!(s.execute("history.list", bad.clone()).is_err(), "{bad}");
    }
}

/// A listed point goes back in as it is, and a few keyframes are listed whole.
#[test]
fn listed_values_can_be_set_again() {
    let mut s = session();
    let clip = last_clip(&s);
    let set = |s: &mut Session, value: Value, extra: Value| {
        let mut params = json!({"clip": clip.id.0, "effect": "motion", "param": "position", "value": value});
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        s.execute("effects.setParam", params).unwrap();
        change_of(&newest(s), &clip)["fields"]["effects.motion.position"].clone()
    };
    let moved = set(&mut s, json!([100.0, 50.0]), json!({}));
    assert_eq!(moved[1], json!([100.0, 50.0]));
    assert_eq!(set(&mut s, moved[0].clone(), json!({})), json!([moved[1], moved[0]]));

    s.execute("effects.toggleAnimation", json!({"clip": clip.id.0, "effect": "motion", "param": "position"})).unwrap();
    let mut fields = Value::Null;
    for frame in 1..=5 {
        fields = set(&mut s, json!([f64::from(frame), 0.0]), json!({"time": clip.start.0 + clip.duration.0 / 10 * i64::from(frame), "keyframe": true}));
    }
    let keyframes = fields[1]["keyframes"].as_array().unwrap_or_else(|| panic!("{fields}"));
    assert_eq!(keyframes.last().unwrap()["value"], json!([5.0, 0.0]), "{fields}");
}

/// A project file leaves out what is at its default, but a change from it still gives the old value.
#[test]
fn a_change_from_a_default_gives_the_default() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("clip.speedDuration", json!({"clips": [clip.id.0], "maintainPitch": true, "interpolation": "opticalFlow"})).unwrap();
    let fields = change_of(&newest(&mut s), &clip)["fields"].clone();
    assert_eq!(fields, json!({"maintainPitch": [false, true], "timeInterpolation": ["frameSampling", "opticalFlow"]}));

    let id = active(&s).0;
    s.edit("Audio Source", |p, _| {
        let clip = p.sequence_mut(id).unwrap().video_tracks[0].items.last_mut().unwrap();
        (clip.source_channels, clip.audio_stream) = (vec![1], 2);
        clip.multicam = Some(Default::default());
        Ok(())
    })
    .unwrap();
    let fields = change_of(&newest(&mut s), &clip)["fields"].clone();
    assert_eq!((&fields["audioStream"], &fields["sourceChannels"]), (&json!([0, 2]), &json!([[], [1]])));
    assert_eq!(fields["multicam"][0], Value::Null, "nothing was set");
}

/// Two text layers have the same effect id, so their own ids show the new order.
#[test]
fn a_new_order_of_graphic_layers_is_listed() {
    let mut s = session();
    let clip = s.execute("graphics.newText", json!({"text": "One"})).unwrap()["clip"].as_u64().unwrap();
    s.execute("graphics.newText", json!({"text": "Two", "clip": clip})).unwrap();
    s.execute("graphics.arrangeLayer", json!({"clip": clip, "layer": 1, "to": "back"})).unwrap();
    let step = newest(&mut s);
    let change = step["changes"].as_array().unwrap().iter().find(|c| c["clip"] == clip).unwrap_or_else(|| panic!("{step}"));
    assert_eq!(change["fields"].as_object().unwrap().keys().collect::<Vec<_>>(), ["effects"], "{step}");
    let layers = |side: usize| {
        let names = change["fields"]["effects"][side].as_array().unwrap();
        names.iter().filter(|name| name.as_str().unwrap().contains('@')).cloned().collect::<Vec<_>>()
    };
    assert_eq!(layers(0).len(), 2, "{step}");
    assert_eq!(layers(1), [layers(0)[1].clone(), layers(0)[0].clone()]);
}

/// Which of several alike effects went is not guessed, so the ones that stayed don't read as edited.
#[test]
fn removing_one_of_two_alike_effects_is_not_an_edit_of_the_other() {
    let mut s = session();
    let clip = last_clip(&s);
    for _ in 0..2 {
        s.execute("effects.apply", json!({"clips": [clip.id.0], "effect": "gaussian_blur"})).unwrap();
    }
    let first = last_clip(&s).effects.iter().position(|e| e.effect == "gaussian_blur").unwrap();
    s.execute("effects.setParam", json!({"clip": clip.id.0, "effect": first, "param": "blurriness", "value": 40.0})).unwrap();
    s.execute("effects.remove", json!({"clip": clip.id.0, "index": first})).unwrap();
    let step = newest(&mut s);
    let fields = change_of(&step, &clip)["fields"].clone();
    assert_eq!(fields.as_object().unwrap().keys().collect::<Vec<_>>(), ["effects"], "{step}");
}

/// Saving under a new name and reading a changed media file again are not edits of the last step.
#[test]
fn what_filmcraft_notes_itself_is_not_listed() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("timeline.trim", json!({"clip": clip.id.0, "edge": "out", "mode": "regular", "deltaFrames": -5})).unwrap();
    let before = newest(&mut s);
    let project = std::sync::Arc::make_mut(&mut s.project);
    project.name = "v2".into();
    project.root.name = "v2".into();
    for item in project.items.values_mut() {
        if let filmcraft_project::ItemKind::Media(media) = &mut item.kind {
            media.identity = Some(filmcraft_project::MediaIdentity { size: 1, fingerprint: 2 });
        }
    }
    assert_eq!(newest(&mut s), before);
}

/// A trim that is still running has no step yet, so it doesn't show as part of the last one.
#[test]
fn a_running_dynamic_trim_is_not_listed_under_the_last_step() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("clip.rename", json!({"clip": clip.id.0, "name": "Outro"})).unwrap();
    let before = details(&mut s);
    s.execute("trim.selectNearest", json!({"kind": "trim"})).unwrap();
    s.execute("trim.shuttle", json!({"direction": "reverse", "clock": 0.0})).unwrap();
    let project = s.project.clone();
    s.execute("trim.tick", json!({"clock": 0.5})).unwrap();
    assert_ne!(*s.project, *project, "the edit point moves");
    assert_eq!(details(&mut s), before);
    s.execute("trim.shuttleStop", json!({"clock": 0.5})).unwrap();
    assert_ne!(details(&mut s), before, "a step of its own once it stops");
}

/// A subclip turned into a clip of its own: what only one of the two has is null in the other, not a default.
#[test]
fn a_new_kind_of_item_has_no_values_of_the_old_kind() {
    let mut s = session();
    let media = s.project.items.values().find(|item| item.as_media().is_some()).unwrap().id;
    s.execute("source.open", json!({"item": media.0})).unwrap();
    let second = filmcraft_time::TICKS_PER_SECOND;
    s.execute("project.setMarks", json!({"item": media.0, "in": second, "out": 2 * second})).unwrap();
    let sub = s.execute("clip.makeSubclip", json!({})).unwrap()["item"].clone();
    s.execute("clip.editSubclip", json!({"item": sub, "convertToMaster": true})).unwrap();
    let step = newest(&mut s);
    let fields = &step["changes"].as_array().unwrap().iter().find(|c| c["item"] == sub).unwrap()["fields"];
    assert_eq!(fields["restrictTrims"], json!([true, null]), "{step}");
    assert_eq!(fields["parent"], json!([media.0, null]), "{step}");
}

/// A clip with very many effects doesn't flood the answer with their names.
#[test]
fn a_long_list_of_effects_is_left_out() {
    let mut s = session();
    let clip = last_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip.id.0], "effect": "gaussian_blur"})).unwrap();
    let id = active(&s).0;
    s.edit("Many Effects", |p, _| {
        let effects = &mut p.sequence_mut(id).unwrap().video_tracks[0].items.last_mut().unwrap().effects;
        let blur = effects.last().unwrap().clone();
        effects.extend(vec![blur; 200]);
        Ok(())
    })
    .unwrap();
    let fields = change_of(&newest(&mut s), &clip)["fields"].clone();
    assert_eq!(fields["effects"][1], "(too long to show)", "{fields}");
}

/// A step that moves more clips than are listed still says what else it did.
#[test]
fn the_edit_itself_is_listed_before_the_clips_it_moved() {
    let mut s = session();
    let (id, clip) = (active(&s).0, last_clip(&s));
    s.edit("Many Clips", |p, _| {
        let ids: Vec<_> = (0..60).map(|_| filmcraft_project::ClipId(p.alloc_id())).collect();
        let track = &mut p.sequence_mut(id).unwrap().video_tracks[0];
        track.items.extend(ids.iter().zip(1..).map(|(id, n)| TrackItem {
            id: *id,
            start: clip.start + filmcraft_time::Tick(clip.duration.0 * n),
            ..clip.clone()
        }));
        Ok(())
    })
    .unwrap();
    s.edit("Ripple", |p, _| {
        let track = &mut p.sequence_mut(id).unwrap().video_tracks[0];
        track.items.iter_mut().for_each(|clip| clip.start.0 += 10);
        track.items.last_mut().unwrap().duration.0 -= 10;
        Ok(())
    })
    .unwrap();
    let step = newest(&mut s);
    assert_eq!(step["changes"][0]["clip"], last_clip(&s).id.0);
    // the others, all moved by the same time, are one change
    let moved = &step["changes"][1];
    let count = active(&s).1.video_tracks[0].items.len() - 1;
    assert_eq!(step["changes"].as_array().unwrap().len(), 2, "{step}");
    assert_eq!((&moved["change"], &moved["by"], &moved["clipCount"]), (&json!("moved"), &json!(10), &json!(count)));
    assert_eq!(moved["clips"].as_array().unwrap().len(), 50);
}

/// A few clips that moved are listed one by one, and a step with very many different changes counts the rest.
#[test]
fn a_few_moved_clips_and_the_first_of_many_changes_are_listed() {
    let mut s = session();
    let (id, clip) = (active(&s).0, last_clip(&s));
    let mut add = |count: i64| {
        s.edit("Add", |p, _| {
            let ids: Vec<_> = (0..count).map(|_| filmcraft_project::ClipId(p.alloc_id())).collect();
            let track = &mut p.sequence_mut(id).unwrap().video_tracks[0];
            let end = track.items.last().unwrap().end();
            track.items.extend(ids.iter().zip(0..).map(|(id, n)| TrackItem {
                id: *id,
                start: end + filmcraft_time::Tick(clip.duration.0 * n),
                ..clip.clone()
            }));
            Ok(())
        })
        .unwrap();
        newest(&mut s)
    };
    let added = add(60);
    assert_eq!((added["changes"].as_array().unwrap().len(), &added["moreChanges"]), (50, &json!(10)));
    s.edit("Move Three", |p, _| {
        p.sequence_mut(id).unwrap().video_tracks[0].items.iter_mut().rev().take(3).for_each(|clip| clip.start.0 += 10);
        Ok(())
    })
    .unwrap();
    let step = newest(&mut s);
    assert_eq!(step["changes"].as_array().unwrap().len(), 3);
    assert!(step["changes"].as_array().unwrap().iter().all(|c| c["change"] == "edited" && c["fields"]["start"].is_array()), "{step}");
}

/// A step that removes more clips than are listed still says that the rest moved.
#[test]
fn many_removed_clips_do_not_hide_the_clips_that_moved() {
    let mut s = session();
    let (id, clip) = (active(&s).0, last_clip(&s));
    s.edit("Add", |p, _| {
        let ids: Vec<_> = (0..70).map(|_| filmcraft_project::ClipId(p.alloc_id())).collect();
        let copy =
            |(id, n): (&filmcraft_project::ClipId, i64)| TrackItem { id: *id, start: clip.end() + filmcraft_time::Tick(clip.duration.0 * n), ..clip.clone() };
        p.sequence_mut(id).unwrap().video_tracks[0].items.extend(ids.iter().zip(0..).map(copy));
        Ok(())
    })
    .unwrap();
    s.edit("Ripple Delete", |p, _| {
        let items = &mut p.sequence_mut(id).unwrap().video_tracks[0].items;
        let moved = items.split_off(items.len() - 10);
        items.truncate(items.len() - 60);
        items.extend(moved.into_iter().map(|moved| TrackItem { start: moved.start - clip.duration, ..moved }));
        Ok(())
    })
    .unwrap();
    let step = newest(&mut s);
    let changes = step["changes"].as_array().unwrap();
    assert_eq!((changes.len(), &step["moreChanges"]), (50, &json!(11)));
    assert!(changes[..49].iter().all(|change| change["change"] == "removed"));
    assert_eq!((&changes[49]["change"], &changes[49]["clipCount"]), (&json!("moved"), &json!(10)));
}

/// A removed clip is in no other answer, so its step says where it was.
#[test]
fn a_removed_clip_says_where_it_was() {
    let mut s = session();
    let (clip, track) = (last_clip(&s), active(&s).1.video_tracks[0].id.0);
    s.execute("edit.clear", json!({"clips": [clip.id.0]})).unwrap();
    let removed = change_of(&newest(&mut s), &clip);
    assert_eq!((&removed["change"], &removed["trackId"]), (&json!("removed"), &json!(track)));
    assert_eq!((&removed["start"], &removed["duration"]), (&json!(clip.start.0), &json!(clip.duration.0)));
}

/// The start timecode that somebody sets is an edit, though it is kept with what was read from the file.
#[test]
fn a_start_timecode_set_by_hand_is_listed() {
    let mut s = session();
    let media = s.project.items.values().find(|item| item.as_media().is_some()).unwrap().id;
    let mut modify = |change: Value| {
        let mut params = json!({"item": media.0});
        params.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        s.execute("clip.modifyTimecode", params).unwrap();
        newest(&mut s)["changes"][0]["fields"]["startTimecode"].clone()
    };
    assert_eq!(modify(json!({"timecode": "01:00:00:00"})), json!([null, "01:00:00:00"]));
    assert_eq!(modify(json!({"timecode": "02:00:00:00"})), json!(["01:00:00:00", "02:00:00:00"]));
    assert_eq!(modify(json!({"tapeName": "A001"})), Value::Null, "the timecode stayed");
    assert_eq!(modify(json!({"reset": true})), json!(["02:00:00:00", null]));
}

/// The timecode is shown at the rate the footage is interpreted at, as Modify Timecode reads it. A new rate alone is no
/// new timecode.
#[test]
fn a_start_timecode_is_shown_at_the_interpreted_rate() {
    let mut s = session();
    let media = s.project.items.values().find(|item| item.as_media().is_some_and(|m| m.info.video.is_some())).unwrap().id;
    let interpret = |s: &mut Session, rate: FrameRate| {
        s.edit("Interpret Footage", |project, _| {
            project.item_mut(media).and_then(|item| item.as_media_mut()).unwrap().interpret.frame_rate = Some(rate);
            Ok(())
        })
        .unwrap();
        newest(s)["changes"][0]["fields"].clone()
    };
    interpret(&mut s, FrameRate::new(50, 1));
    s.execute("clip.modifyTimecode", json!({"item": media.0, "timecode": "01:00:00:00"})).unwrap();
    assert_eq!(newest(&mut s)["changes"][0]["fields"]["startTimecode"], json!([null, "01:00:00:00"]));
    let slower = interpret(&mut s, FrameRate::FPS_25);
    assert!(slower.as_object().is_some_and(|fields| !fields.is_empty() && !fields.contains_key("startTimecode")), "{slower}");
}

/// A file that changed on disk brings back its own timecode. The step before that didn't do it, and a step that typed
/// one still shows it after an undo.
#[test]
fn a_timecode_read_again_from_the_file_is_no_edit() {
    for seconds in [1, 2] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("take.wav");
        let write = |seconds: usize, level: f32| {
            std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![level; 48_000 * seconds], 48_000)).unwrap();
            let changed = std::time::SystemTime::now() + std::time::Duration::from_secs_f32(level * 100.0);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(changed).unwrap();
        };
        write(1, 0.1);
        let mut s = Session::default();
        let imported = s.execute("file.import", json!({"paths": [path]})).unwrap();
        let item = ItemId(imported["items"][0].as_u64().unwrap());
        let start = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.start_timecode;
        s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:00:00:00"})).unwrap();
        let typed = newest(&mut s);
        assert_eq!(typed["changes"][0]["fields"]["startTimecode"], json!([null, "01:00:00:00"]));
        s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "02:00:00:00"})).unwrap();
        let again = newest(&mut s);
        s.execute("clip.modifyTimecode", json!({"item": item.0, "tapeName": "A001"})).unwrap();
        let tape = newest(&mut s);
        // the first look only remembers the file
        s.execute("media.refreshChanged", json!({})).unwrap();
        write(seconds, 0.2);
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}));
        assert_eq!(start(&s), None, "the file's own");
        assert_eq!(newest(&mut s), tape);

        for expected in [again, typed] {
            s.execute("edit.undo", json!({})).unwrap();
            assert!(start(&s).is_some(), "typed");
            assert_eq!(newest(&mut s), expected, "a file of {seconds} s");
        }
    }
}

/// The notes that clips moved together take at most five of the places that other changes need.
#[test]
fn other_changes_keep_most_of_the_places() {
    for (removed, groups, listed) in [(49, 1, (49, 1)), (10, 2, (10, 2)), (100, 20, (45, 5)), (0, 80, (0, 50))] {
        let mut changes: Vec<Value> = (0..groups).map(|by| json!({"change": "moved", "by": by})).collect();
        changes.extend((0..removed).map(|clip| json!({"clip": clip, "change": "removed"})));
        keep_the_most_telling(&mut changes);
        let count = |change: &str| changes.iter().filter(|c| c["change"] == change).count();
        assert_eq!((count("removed"), count("moved")), listed, "{removed} removed, {groups} groups");
    }
}

/// One new value on a long curve is listed without the keyframes that stayed.
#[test]
fn a_long_curve_lists_the_keyframes_that_changed() {
    let mut s = session();
    let clip = last_clip(&s);
    let rotation = |more: Value| {
        let mut params = json!({"clip": clip.id.0, "effect": "motion", "param": "rotation"});
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        params
    };
    s.execute("effects.toggleAnimation", rotation(json!({}))).unwrap();
    let mut set = |n: i64, value: f64| {
        let time = clip.start.0 + clip.duration.0 / 100 * n;
        s.execute("effects.setParam", rotation(json!({"value": value, "time": time, "keyframe": true}))).unwrap();
        change_of(&newest(&mut s), &clip)["fields"]["effects.motion.rotation"].clone()
    };
    (1..=60).for_each(|n| drop(set(n, 1.0)));
    let changed = set(30, 5.0);
    for (side, value) in [(0, 1.0), (1, 5.0)] {
        let keyframes = changed[side]["keyframes"].as_array().unwrap();
        assert_eq!((keyframes.len(), &keyframes[0]["value"]), (1, &json!(value)), "{changed}");
        assert!(changed[side]["unchanged"].as_u64().unwrap() >= 59, "{changed}");
    }
    let added = set(70, 2.0);
    assert_eq!((&added[0]["keyframes"], &added[1]["keyframes"][0]["value"]), (&json!([]), &json!(2.0)), "{added}");
}

/// Without `details` the answer is the labels alone, as before.
#[test]
fn without_details_only_the_labels_are_listed() {
    let mut s = session();
    s.execute("file.newBin", json!({"name": "A"})).unwrap();
    s.execute("file.newBin", json!({"name": "B"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let label = s.history.undo[0].0.clone();
    for params in [json!({}), json!({"details": false}), json!({"details": null})] {
        assert_eq!(s.execute("history.list", params).unwrap(), json!({"undo": [label], "redo": [label]}));
    }
}
