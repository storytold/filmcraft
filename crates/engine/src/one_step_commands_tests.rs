//! Commands that make several edits are one undo step also when the undo history is full, or has
//! room for only some of those edits.

use std::sync::Arc;

use filmcraft_project::ClipId;
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;

const LIMIT: usize = 4;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn run(s: &mut Session, cmd: &str, p: Value) -> Value {
    s.execute(cmd, p).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn rename(s: &mut Session, name: &str) {
    s.edit("Rename", |p, _| {
        p.root.name = name.into();
        Ok(())
    })
    .unwrap();
}

/// Leave the history with space for `room` more steps.
fn fill(s: &mut Session, room: usize) {
    s.history.clear();
    s.history.limit = LIMIT;
    for n in 0..LIMIT - room {
        rename(s, &format!("Edit {n}"));
    }
}

fn labels(s: &Session) -> Vec<String> {
    s.history.undo.iter().map(|h| h.0.clone()).collect()
}

/// `cmd`, run on what `setup` makes, is the one undo step `label`: one undo restores the project
/// from before it, one redo brings it back, and the edits before it can still be undone.
fn one_step(label: &str, cmd: &str, setup: impl Fn(&mut Session) -> Value) {
    for room in [0, 1] {
        let mut s = demo();
        let p = setup(&mut s);
        fill(&mut s, room);
        let before = Arc::clone(&s.project);
        run(&mut s, cmd, p);
        let after = Arc::clone(&s.project);
        assert!(*after != *before, "{cmd} edits the project");
        let mut steps = vec!["Rename"; LIMIT - 1];
        steps.push(label);
        assert_eq!(labels(&s), steps, "{cmd} with room for {room}");
        run(&mut s, "edit.undo", json!({}));
        assert!(*s.project == *before, "{cmd} with room for {room}: one undo takes all of it back");
        run(&mut s, "edit.redo", json!({}));
        assert!(*s.project == *after, "{cmd} with room for {room}: one redo brings it back");
        run(&mut s, "edit.undo", json!({}));
        run(&mut s, "edit.undo", json!({}));
        assert!(s.project.root.name != before.root.name, "{cmd} with room for {room}: the edit before it can be undone");
    }
}

/// `cmd`, run on what `setup` makes, fails part-way: the project and all of the history are as
/// before it, with the history full and with a step to redo.
fn fails_whole(cmd: &str, setup: impl Fn(&mut Session) -> Value) {
    let steps = |h: &[crate::HistoryStep]| -> Vec<_> { h.iter().map(|h| (h.0.clone(), Arc::as_ptr(&h.1))).collect() };
    for redo in [false, true] {
        let mut s = demo();
        let p = setup(&mut s);
        fill(&mut s, 0);
        if redo {
            run(&mut s, "edit.undo", json!({}));
        }
        let before = Arc::clone(&s.project);
        let history = (steps(&s.history.undo), steps(&s.history.redo));
        assert_eq!((history.0.len(), history.1.len()), if redo { (LIMIT - 1, 1) } else { (LIMIT, 0) });
        s.execute(cmd, p).expect_err(cmd);
        assert!(*s.project == *before, "{cmd}, redo {redo}: nothing is left of it");
        assert_eq!((steps(&s.history.undo), steps(&s.history.redo)), history, "{cmd}, redo {redo}");
        run(&mut s, "edit.undo", json!({}));
        assert!(s.project.root.name != before.root.name, "{cmd}, redo {redo}: the edit before it can be undone");
    }
}

fn item(s: &Session, name: &str) -> u64 {
    s.project.items.values().find(|i| i.name == name).unwrap_or_else(|| panic!("no {name}")).id.0
}

/// Three of the demo project's clips, marked to three seconds each.
fn shots(s: &mut Session) -> Vec<u64> {
    let ids = ["Misty_Forest.mp4", "Ocean_Sunset.mp4", "Aurora_Timelapse.mp4"].map(|n| item(s, n)).to_vec();
    let out = s.sequence_rate().tick_of(71).0;
    for id in &ids {
        run(s, "project.setMarks", json!({"item": id, "in": 0, "out": out}));
    }
    ids
}

fn text_clip(s: &mut Session) -> u64 {
    run(s, "graphics.newText", json!({"text": "Headline"}))["clip"].as_u64().unwrap()
}

fn dir(name: &str) -> String {
    tmp_dir(&format!("one-step-{name}")).to_string_lossy().into_owned()
}

#[test]
fn trims_of_several_edit_points() {
    one_step("Trim by Frames", "trim.nudge", |s| {
        run(s, "sequence.linkedSelection", json!({"on": false}));
        let clips: Vec<ClipId> = s.active_sequence().unwrap().video_tracks[0].items.iter().take(3).map(|c| c.id).collect();
        for c in clips {
            run(s, "trim.selectEditPoint", json!({"clip": c.0, "edge": "out", "kind": "trim", "add": true}));
        }
        json!({"frames": -2})
    });
    one_step("Extend Edit to Playhead", "trim.extendToPlayhead", |s| {
        run(s, "sequence.linkedSelection", json!({"on": false}));
        // a clip on V1 and one on V2 over it that ends elsewhere; the playhead is in both
        let (frame, q) = (s.sequence_rate().frame_duration(), s.active_sequence().unwrap());
        let pairs = q.video_tracks[0].items.iter().flat_map(|a| q.video_tracks[1].items.iter().map(move |b| (a, b)));
        let (a, b) = pairs.into_iter().find(|(a, b)| a.end() != b.end() && a.end().min(b.end()) - a.start.max(b.start) > frame + frame).unwrap();
        let (clips, at) = ([a.id, b.id], a.start.max(b.start) + frame);
        s.set_playhead(at);
        for c in clips {
            run(s, "trim.selectEditPoint", json!({"clip": c.0, "edge": "out", "kind": "trim", "add": true}));
        }
        json!({})
    });
    one_step("Apply Default Transitions", "trim.applyDefaultTransition", |s| {
        run(s, "sequence.linkedSelection", json!({"on": true}));
        let c = s.active_sequence().unwrap().video_tracks[0].items[1].id;
        run(s, "trim.selectEditPoint", json!({"clip": c.0, "edge": "in", "kind": "roll"}));
        json!({})
    });
}

#[test]
fn normalize_mix_track() {
    one_step("Normalize Mix Track", "sequence.normalizeMixTrack", |s| {
        // so quiet that the fader reaches its top without reaching the target
        for i in 1..=s.active_sequence().unwrap().audio_tracks.len() {
            run(s, "mixer.setStrip", json!({"strip": format!("A{i}"), "volumeDb": -60.0}));
        }
        json!({"db": 0.0})
    });
}

#[test]
fn paste_media() {
    let dir = tmp_dir("one-step-paste");
    let paths: Vec<String> = ["a.png", "b.png"]
        .iter()
        .map(|n| {
            let path = dir.join(n);
            image::RgbaImage::from_pixel(32, 18, image::Rgba([40, 120, 200, 255])).save(&path).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    one_step("Paste", "edit.pasteMedia", |_| json!({"paths": paths}));
}

#[test]
fn voice_over() {
    one_step("Record Voice-over", "audio.voiceover.stop", |s| {
        run(s, "sequence.addTracks", json!({"video": 0, "audio": 1}));
        let track = format!("A{}", s.active_sequence().unwrap().audio_tracks.len());
        s.voiceover.input = Some(Box::new(crate::voiceover::SyntheticInput::clicks()));
        let t = |sec: f64| filmcraft_time::Tick::from_seconds_f64(sec).0;
        run(s, "audio.voiceover.start", json!({"track": track, "time": t(2.0)}));
        json!({"time": t(3.0), "dir": dir("voice")})
    });
}

#[test]
fn narrations() {
    one_step("New Narration", "tts.create", |_| json!({"text": "One two three.", "dir": dir("narration")}));
    one_step("Edit Narration", "tts.edit", |s| {
        let r = run(s, "tts.create", json!({"text": "One two three.", "dir": dir("narration-edit")}));
        json!({"clip": r["clip"], "text": "Four."})
    });
    // every track is locked, so it adds one; then the file can't be written
    fails_whole("tts.create", |s| {
        for i in 1..=s.active_sequence().unwrap().audio_tracks.len() {
            run(s, "timeline.setTrack", json!({"track": format!("A{i}"), "locked": true}));
        }
        let file = tmp_dir("one-step-narration-fails").join("file");
        std::fs::write(&file, b"").unwrap();
        json!({"text": "One two three.", "dir": file.join("sub").to_string_lossy()})
    });
}

#[test]
fn automate_to_sequence() {
    let new_sequence = |s: &mut Session| run(s, "file.newSequence", json!({"name": "Auto", "fps": 23.976}));
    for method in ["insert", "overwrite"] {
        one_step("Automate to Sequence", "clip.automateToSequence", |s| {
            let ids = shots(s);
            new_sequence(s);
            json!({"items": ids, "method": method, "overlapFrames": 12})
        });
        // the last item is a sequence that holds the active one
        fails_whole("clip.automateToSequence", |s| {
            let mut ids = shots(s);
            let outer = s.state.active_sequence.unwrap();
            new_sequence(s);
            let inner = s.state.active_sequence.unwrap();
            run(s, "sequence.open", json!({"item": outer.0}));
            run(s, "timeline.place", json!({"item": inner.0, "seconds": 500.0, "duration": s.sequence_rate().tick_of(48).0}));
            run(s, "sequence.open", json!({"item": inner.0}));
            ids.push(outer.0);
            json!({"items": ids, "method": method, "ordering": "selection", "overlapFrames": 0})
        });
    }
}

#[test]
fn clip_commands() {
    one_step("New Sequence From Clip", "file.newSequenceFromClip", |s| json!({"items": shots(s)}));
    one_step("Extract Audio", "clip.extractAudio", |s| {
        let ids = ["Misty_Forest.mp4", "Ocean_Sunset.mp4"].map(|n| item(s, n));
        json!({"items": ids, "dir": dir("extract")})
    });
}

#[test]
fn graphics_templates() {
    let template = |s: &mut Session| {
        let d = tmp_dir("one-step-template");
        let clip = run(s, "graphics.newText", json!({"text": "Headline"}))["clip"].clone();
        let controls = json!([{"layer": 0, "param": "text", "name": "Headline"}, {"layer": 0, "param": "size", "name": "Size"}]);
        run(s, "graphics.template.export", json!({"clip": clip, "name": "Title", "path": d.join("title.fcgt").to_string_lossy(), "controls": controls}));
        let path = d.join("title.fcgt").to_string_lossy().into_owned();
        s.set_playhead(filmcraft_time::Tick::from_seconds_f64(600.0));
        json!({"template": path, "values": {"Headline": "News", "Size": 40}})
    };
    one_step("Apply Graphics Template", "graphics.template.apply", template);
    fails_whole("graphics.template.apply", |s| {
        let mut p = template(s);
        p["values"]["Nope"] = json!(1);
        p
    });
    one_step("Change Template Property", "graphics.template.set", |s| {
        let p = template(s);
        let clip = run(s, "graphics.template.apply", p)["clip"].clone();
        json!({"clip": clip, "values": {"Headline": "Other", "Size": 60}})
    });
    one_step("Upgrade Caption to Graphic", "graphics.upgradeCaption", |s| {
        for at in [600, 610] {
            run(s, "captions.add", json!({"text": "Hello", "seconds": at, "durationSeconds": 2}));
        }
        let tracks = run(s, "captions.list", json!({}))["tracks"].clone();
        let ids: Vec<Value> = tracks[0]["captions"].as_array().unwrap().iter().filter(|c| c["text"] == "Hello").map(|c| c["id"].clone()).collect();
        json!({"captions": ids})
    });
}

/// Exporting a graphic as a template gives its layers ids; that is not a step to undo, and takes
/// no step from the history.
#[test]
fn template_export_adds_no_step() {
    for room in [0, 1] {
        let mut s = demo();
        let clip = text_clip(&mut s);
        s.edit_sequence("Old layer", |q, _, _| {
            for e in &mut q.find_item_mut(ClipId(clip)).unwrap().1.effects {
                e.layer = None;
            }
            Ok(())
        })
        .unwrap();
        fill(&mut s, room);
        let (before, steps) = (Arc::clone(&s.project), s.history.undo.len());
        let path = tmp_dir("one-step-export").join("t.fcgt");
        run(&mut s, "graphics.template.export", json!({"clip": clip, "name": "T", "path": path.to_string_lossy()}));
        assert!(*s.project != *before, "the layers got their ids");
        assert_eq!((s.history.undo.len(), s.history.undo.last().unwrap().1.root.name.clone()), (steps, format!("Edit {}", LIMIT as i64 - room as i64 - 2)));
    }
}

#[test]
fn a_polygon_with_its_sides() {
    one_step("New Graphic", "graphics.newPolygon", |_| json!({"sides": 5}));
    one_step("Add Graphic Layer", "graphics.newPolygon", |s| json!({"clip": text_clip(s), "sides": 5}));
}

#[test]
fn unstacking_cards() {
    one_step("Unstack Clips", "project.freeform.unstack", |s| {
        let ids = shots(s);
        run(s, "project.freeform.stack", json!({"items": ids}));
        json!({"items": [ids[0]]})
    });
}

fn command(label: &str) -> &'static str {
    crate::command_specs().iter().find(|c| c.label == label).unwrap_or_else(|| panic!("no command {label}")).id
}

/// The commands of the Color Grading panel put the effect on a clip that has none.
#[test]
fn color_grading_of_a_clip_without_it() {
    // a text clip, selected, with the playhead on it
    let ungraded = |s: &mut Session| {
        run(s, "playhead.set", json!({"seconds": 8}));
        text_clip(s)
    };
    for (label, cmd, p) in [
        ("Creative Look", "Set Creative Look", json!({"lut": "builtin:look-monochrome"})),
        ("Input LUT", "Set Input LUT", json!({"lut": "builtin:look-monochrome"})),
        ("Color Grading Section", "Toggle Color Grading Section", json!({"section": "vignette", "on": false})),
        ("Apply Match", "Apply Match", json!({"referenceTime": 0})),
    ] {
        one_step(label, command(cmd), |s| {
            ungraded(s);
            p.clone()
        });
    }
    // the reference frame is in the clip itself
    fails_whole(command("Apply Match"), |s| {
        let clip = ungraded(s);
        json!({"clip": clip, "referenceTime": s.playhead().0})
    });
}

#[test]
fn a_look_from_a_file() {
    let file = std::path::Path::new(&dir("look")).join("half.cube");
    std::fs::write(&file, "LUT_3D_SIZE 2\n0 0 0\n0.5 0 0\n0 0.5 0\n0.5 0.5 0\n0 0 0.5\n0.5 0 0.5\n0 0.5 0.5\n0.5 0.5 0.5\n").unwrap();
    for (label, cmd) in [("Creative Look", "Set Creative Look"), ("Input LUT", "Set Input LUT")] {
        one_step(label, command(cmd), |s| json!({"clip": text_clip(s), "path": file}));
        // no video clip to put it on
        fails_whole(command(cmd), |s| {
            run(s, "edit.deselectAll", json!({}));
            json!({"path": file})
        });
    }
}
