//! Tests of [`crate::custom_actions`]: action files are read from the data folder without trusting
//! them, run only allowed commands, and one run is one undo step that is taken back whole when a
//! step fails.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_project::{ClipId, EffectKind, TrackKind, Transition};
use serde_json::{Value, json};

use crate::Session;
use crate::custom_actions::{FILE_NAME, FOLDER, file};
use crate::media_test_util::tmp_dir;

const LABEL: &str = r#"{"command":"edit.label","target":"selectedClips","params":{"label":"Violet"}}"#;

/// A data folder whose `Custom Actions` folder holds `files` (folder name, file text).
fn data_dir(files: &[(&str, &str)]) -> PathBuf {
    // `tmp_dir` names a folder by the clock: the count keeps two tests that start together apart
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = tmp_dir(&format!("custom-actions-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
    for (folder, text) in files {
        let d = dir.join(FOLDER).join(folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(FILE_NAME), text).unwrap();
    }
    dir
}

/// The demo project, with the action files of `dir` loaded.
fn demo(dir: &Path) -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.custom_actions.set_dir(dir);
    s
}

/// An action file with one action, `go`, that runs `steps`.
fn one_action(id: &str, steps: &str) -> String {
    format!(r#"{{"schema":1,"id":"{id}","name":"Test {id}","actions":[{{"id":"go","steps":[{steps}]}}]}}"#)
}

/// Fades at the free edges of the selected video clips.
fn fade() -> String {
    let step = |only: &str, edge: &str| {
        format!(r#"{{"command":"sequence.applyVideoTransition","target":"selectedVideoClips","only":"{only}","params":{{"edge":"{edge}","frames":6}}}}"#)
    };
    one_action("fade", &format!("{},{}", step("freeStart", "in"), step("freeEnd", "out")))
}

/// The demo project without any transition, with [`fade`] loaded.
fn fade_demo() -> Session {
    let mut s = demo(&data_dir(&[("fade", &fade())]));
    clear_transitions(&mut s);
    s
}

fn clear_transitions(s: &mut Session) {
    s.edit("Clear Transitions", |p, st| {
        let q = p.sequence_mut(st.active_sequence.unwrap()).unwrap();
        for t in q.all_tracks_mut() {
            t.transitions.clear();
        }
        Ok(())
    })
    .unwrap();
}

fn run(s: &mut Session, id: &str) -> crate::Result<Value> {
    s.execute("customActions.run", json!({"file": id}))
}

fn listed(s: &mut Session) -> Vec<Value> {
    s.execute("customActions.list", json!({})).unwrap()["files"].as_array().unwrap().clone()
}

fn in_folder<'a>(list: &'a [Value], folder: &str) -> &'a Value {
    list.iter().find(|p| p["folder"] == folder).unwrap_or_else(|| panic!("no folder {folder}: {list:?}"))
}

/// The clips of track `index` of `kind`, in timeline order.
fn clips(s: &Session, kind: TrackKind, index: usize) -> Vec<ClipId> {
    s.active_sequence().unwrap().tracks(kind)[index].items.iter().map(|i| i.id).collect()
}

fn transitions(s: &Session, index: usize) -> Vec<Transition> {
    s.active_sequence().unwrap().tracks(TrackKind::Video)[index].transitions.clone()
}

#[test]
fn a_broken_file_shows_its_reason_and_the_others_still_load() {
    let good = one_action("good", LABEL);
    let dir = data_dir(&[
        ("a-good", &good),
        ("b-not-json", "{ this is not json"),
        ("c-no-name", r#"{"schema":1,"id":"x"}"#),
        ("d-newer", r#"{"schema":2,"id":"n","name":"N"}"#),
        ("f-same-id", &good),
    ]);
    std::fs::create_dir_all(dir.join(FOLDER).join("e-empty")).unwrap();
    let mut s = demo(&dir);
    let list = listed(&mut s);
    assert_eq!(list.len(), 6, "every folder is listed: {list:?}");
    assert!(in_folder(&list, "a-good")["error"].is_null(), "{list:?}");
    for broken in ["b-not-json", "c-no-name", "d-newer", "e-empty", "f-same-id"] {
        assert!(in_folder(&list, broken)["error"].as_str().is_some_and(|why| !why.is_empty()), "{broken} says why it cannot load");
    }
    s.state.selection = vec![clips(&s, TrackKind::Video, 0)[0]];
    run(&mut s, "good").unwrap();
    assert!(run(&mut s, "x").is_err());
    // reload reads the folder again
    std::fs::write(dir.join(FOLDER).join("c-no-name").join(FILE_NAME), one_action("x", LABEL)).unwrap();
    s.execute("customActions.reload", json!({})).unwrap();
    run(&mut s, "x").unwrap();
}

#[test]
fn hostile_files_are_refused_without_a_panic() {
    let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
    let huge_text = format!(r#"{{"schema":1,"id":"h","name":"{}"}}"#, "n".repeat(100_000));
    let many: Vec<String> = (0..=file::MAX_ACTIONS).map(|n| format!(r#"{{"id":"a{n}"}}"#)).collect();
    let too_many = format!(r#"{{"schema":1,"id":"m","name":"M","actions":[{}]}}"#, many.join(","));
    let too_many_steps = one_action("m", &vec![LABEL; file::MAX_STEPS + 1].join(","));
    let oversized = format!(r#"{{"schema":1,"id":"big","name":"Big","description":"{}"}}"#, " ".repeat(file::MAX_FILE_BYTES as usize));
    let cases = [
        deep.as_str(),
        huge_text.as_str(),
        too_many.as_str(),
        too_many_steps.as_str(),
        oversized.as_str(),
        "",
        "null",
        "[]",
        "\u{0}\u{0}\u{0}",
        r#"{"schema":1e999,"id":"a","name":"A"}"#,
        r#"{"schema":1,"id":"../../etc","name":"A"}"#,
        r#"{"schema":1,"id":"a","name":"A\u202Eevil"}"#,
        r#"{"schema":1,"id":"a","name":"A","run":"rm -rf"}"#,
        r#"{"schema":1,"id":"a","name":"A","actions":[{"id":"x","steps":[{"command":"edit.label","only":"freeStart"}]}]}"#,
        r#"{"schema":1,"id":"a","name":"A","actions":[{"id":"x","steps":[{"command":"markers.add","target":"selectedClips"}]}]}"#,
        r#"{"schema":1,"id":"a","name":"A","actions":[{"id":"x","steps":[{"command":"edit.label","params":{"clips":[1]}}]}]}"#,
    ];
    for text in cases {
        let start: String = text.chars().take(80).collect();
        assert!(file::ActionFile::parse(text.as_bytes()).is_err(), "accepted: {start}");
    }
    // a reason quotes only a short clean piece of the file
    let long_key = format!("{}\u{202E}evil", "k".repeat(50_000));
    let text = format!(r#"{{"schema":1,"id":"a","name":"A",{}:1}}"#, json!(long_key));
    let why = file::ActionFile::parse(text.as_bytes()).unwrap_err();
    assert!(why.chars().count() <= 300 && !why.contains('\u{202E}'), "{why}");
    // parameter names and texts with hidden characters
    for params in [json!({"n".repeat(5_000): "a"}), json!({"na\u{202E}me": "a"}), json!({"name": "shot\u{0}"}), json!({"more": {"deep": ["\u{200B}"]}})] {
        let step = json!({"command": "clip.rename", "target": "selectedClips", "params": params});
        assert!(file::ActionFile::parse(one_action("p", &step.to_string()).as_bytes()).is_err(), "accepted: {step}");
    }
}

#[test]
fn what_a_later_version_reads_is_refused_by_name() {
    let controls = r#"{"schema":1,"id":"a","name":"A","controls":[{"type":"checkbox","id":"c","label":"C"}]}"#.to_string();
    let when = one_action("a", r#"{"command":"edit.label","when":["c"],"params":{"label":"Violet"}}"#);
    let placeholder = one_action("a", r#"{"command":"clip.rename","params":{"name":"Take {n}"}}"#);
    for (text, key) in [(controls, "controls"), (when, "when"), (placeholder, "placeholder")] {
        let why = file::ActionFile::parse(text.as_bytes()).unwrap_err();
        assert!(why.contains(key), "{key}: {why}");
    }
}

#[test]
fn only_allowed_commands_are_run() {
    for command in ["file.save", "file.exportMedia", "file.open", "prefs.set", "customActions.run", "command.list", "no.such.command"] {
        let why = file::ActionFile::parse(one_action("bad", &format!(r#"{{"command":"{command}"}}"#)).as_bytes()).unwrap_err();
        assert!(why.contains(command), "{command}: the reason names the command: {why}");
    }
    for id in file::ALLOWED_COMMANDS {
        assert!(crate::commands::find(id).is_some(), "{id} is a FilmCraft command");
    }
}

#[test]
fn a_parameter_that_is_a_file_path_is_refused() {
    let parses = |command: &str, params: Value| {
        let step = json!({"command": command, "target": "selectedClips", "params": params});
        file::ActionFile::parse(one_action("p", &step.to_string()).as_bytes()).is_ok()
    };
    for path in ["/etc/passwd", "~/Movies/a.mov", "../outside", "C:\\Users\\a", "file:///tmp/a"] {
        assert!(!parses("clip.rename", json!({"name": path})), "{path} was accepted");
    }
    assert!(!parses("clip.rename", json!({"path": "a"})), "a `path` parameter was accepted");
    // without a root, where no free text belongs
    for path in ["Movies/secret.mov", "a\\b.mov", "..", ".", "C:a.mov", "~someone"] {
        assert!(!parses("effects.apply", json!({"effect": path})), "`effect` took {path}");
        assert!(!parses("effects.setParam", json!({"param": "text", "value": path})), "`value` took {path}");
    }
    for words in ["Q: What now?", "~5 minutes"] {
        assert!(parses("effects.setParam", json!({"param": "text", "value": words})), "`{words}` was refused");
    }
    for name in ["Intro / Outro", "Take 2: wide", "50% slower"] {
        assert!(parses("clip.rename", json!({"name": name})), "`{name}` was refused");
    }
}

/// `effects.apply` hands a transition on to a command that works on the selection, not on the
/// step's clips, so `only` and `target` would be ignored: the file is refused instead.
#[test]
fn a_transition_is_not_applied_as_an_effect() {
    let step =
        |effect: &str| json!({"command": "effects.apply", "target": "selectedVideoClips", "only": "freeStart", "params": {"effect": effect}}).to_string();
    let mut s = demo(&data_dir(&[("t", &one_action("t", &step("cross_dissolve")))]));
    clear_transitions(&mut s);
    s.state.selection = clips(&s, TrackKind::Video, 0);
    let before = Arc::clone(&s.project);
    assert!(run(&mut s, "t").is_err(), "{:?}", transitions(&s, 0));
    assert!(Arc::ptr_eq(&before, &s.project));
    let why = listed(&mut s)[0]["error"].as_str().unwrap().to_string();
    assert!(why.contains("sequence.applyVideoTransition"), "{why}");

    let refused = |effect: &str| file::ActionFile::parse(one_action("t", &step(effect)).as_bytes()).err();
    for def in filmcraft_project::effect_defs() {
        let instead = match def.kind {
            EffectKind::VideoTransition => "sequence.applyVideoTransition",
            EffectKind::AudioTransition => "sequence.applyAudioTransition",
            _ => continue,
        };
        assert!(refused(def.id).is_some_and(|why| why.contains(instead)), "{}", def.id);
    }
    // by display name too, in any letter case
    for name in ["cross DISSOLVE", "Constant Power"] {
        assert!(refused(name).is_some(), "{name}");
    }
    // a name that an effect shares with a transition is the effect, as for the command
    assert_eq!(refused("Mosaic"), None);
}

#[test]
fn one_run_is_one_undo_step_and_fades_only_the_outer_edges() {
    let mut s = fade_demo();
    let v1 = clips(&s, TrackKind::Video, 0);
    assert!(v1.len() >= 3, "the demo's V1 is a row of touching clips");
    let overlay = clips(&s, TrackKind::Video, 1)[0];
    let selection: Vec<ClipId> = v1.iter().copied().chain([overlay]).collect();
    s.state.selection = selection.clone();
    let before = Arc::clone(&s.project);
    let (steps, journal) = (s.history.undo.len(), s.journal.len());
    run(&mut s, "fade").unwrap();
    let after = Arc::clone(&s.project);
    for (track, first, last) in [(0, v1[0], *v1.last().unwrap()), (1, overlay, overlay)] {
        let made = transitions(&s, track);
        assert_eq!(made.len(), 2, "one fade in and one fade out: {made:?}");
        assert!(made.iter().any(|t| t.from.is_none() && t.to == Some(first)) && made.iter().any(|t| t.from == Some(last) && t.to.is_none()), "{made:?}");
    }
    assert_eq!(s.history.undo.len(), steps + 1, "four fades, one undo step");
    assert_eq!(s.history.undo.last().unwrap().0, "Test fade");
    assert_eq!(s.journal.len(), journal + 1, "the run is journaled once, not its steps");
    assert_eq!(s.state.selection, selection, "the clips stay selected");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before, "one undo takes all of it back");
    s.execute("edit.redo", json!({})).unwrap();
    assert!(*s.project == *after, "one redo brings it back");
}

#[test]
fn a_failing_step_puts_everything_back_and_says_what_failed() {
    let two = one_action("two", &format!(r#"{LABEL},{{"command":"effects.apply","target":"selectedClips","params":{{"effect":"no such effect"}}}}"#));
    let mut s = demo(&data_dir(&[("two", &two)]));
    let selection = vec![clips(&s, TrackKind::Video, 0)[1], clips(&s, TrackKind::Video, 0)[2]];
    s.state.selection = selection.clone();
    // a step to redo, so the history has both sides to keep
    s.execute("edit.label", json!({"label": "Mango"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let before = Arc::clone(&s.project);
    let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
    let e = run(&mut s, "two").unwrap_err().to_string();
    assert!(Arc::ptr_eq(&before, &s.project), "the first step's label is taken back");
    assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo));
    assert_eq!(s.state.selection, selection);
    for part in ["Test two", "step 2", "Apply Effect", "Nothing was changed"] {
        assert!(e.contains(part), "`{part}` is missing: {e}");
    }
}

/// Taking a run back is no change of the project: a saved one stays saved, a modified one modified.
#[test]
fn a_run_that_is_taken_back_leaves_the_project_as_saved_as_it_was() {
    let two = one_action("two", &format!(r#"{LABEL},{{"command":"effects.apply","target":"selectedClips","params":{{"effect":"no such effect"}}}}"#));
    let dir = data_dir(&[("two", &two), ("one", &one_action("one", LABEL))]);
    let mut s = demo(&dir);
    s.state.selection = vec![clips(&s, TrackKind::Video, 0)[0]];
    let path = dir.join("saved.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(!s.is_dirty(), "the premise: saved");
    let (project, revision) = (Arc::clone(&s.project), s.revision);
    run(&mut s, "two").unwrap_err();
    assert!(s.revision > revision, "the premise: the first step edited");
    assert!(Arc::ptr_eq(&project, &s.project));
    assert!(!s.is_dirty(), "a saved project is still saved");
    s.execute("edit.label", json!({"label": "Mango"})).unwrap();
    run(&mut s, "two").unwrap_err();
    assert!(s.is_dirty(), "a modified project is still modified");
    s.execute("file.save", json!({})).unwrap();
    run(&mut s, "one").unwrap();
    assert!(s.is_dirty(), "a run that is kept is a change");
}

#[test]
fn a_clip_on_a_locked_track_fails_the_whole_run() {
    let mut s = fade_demo();
    let overlay = clips(&s, TrackKind::Video, 1)[0];
    let first = clips(&s, TrackKind::Video, 0)[0];
    s.edit("Lock", |p, st| {
        p.sequence_mut(st.active_sequence.unwrap()).unwrap().video_tracks[0].locked = true;
        Ok(())
    })
    .unwrap();
    s.state.selection = vec![overlay, first];
    let before = Arc::clone(&s.project);
    let e = run(&mut s, "fade").unwrap_err().to_string();
    assert!(Arc::ptr_eq(&before, &s.project), "the overlay's fades are taken back too");
    assert!(e.contains("lock"), "{e}");
}

#[test]
fn a_run_with_nothing_to_work_on_says_so_and_changes_nothing() {
    let mut s = fade_demo();
    s.saved_revision = s.revision;
    s.state.selection.clear();
    let steps = s.history.undo.len();
    let e = run(&mut s, "fade").unwrap_err().to_string();
    assert!(e.contains("select"), "{e}");
    assert_eq!(s.history.undo.len(), steps);
    assert!(!s.is_dirty(), "a saved project stays saved");
    // nothing open, and a sequence without tracks: a reason, with and without a target
    let dir = data_dir(&[("fade", &fade()), ("turn", &one_action("turn", r#"{"command":"clip.enable"},{"command":"clip.link"}"#))]);
    let mut closed = Session::default();
    closed.custom_actions.set_dir(&dir);
    let mut bare = demo(&dir);
    bare.edit("Remove Tracks", |p, st| {
        let q = p.sequence_mut(st.active_sequence.unwrap()).unwrap();
        q.video_tracks.clear();
        q.audio_tracks.clear();
        Ok(())
    })
    .unwrap();
    bare.state.selection.clear();
    for s in [&mut closed, &mut bare] {
        let steps = s.history.undo.len();
        for id in ["fade", "turn"] {
            assert!(run(s, id).is_err(), "{id}");
        }
        assert_eq!(s.history.undo.len(), steps);
    }
    // a session without a data folder (web) lists nothing
    let none = Session::default().execute("customActions.list", json!({})).unwrap();
    assert!(none["folder"].is_null() && none["files"] == json!([]), "{none}");
}

#[test]
fn a_run_stays_its_own_undo_step_beside_a_drag() {
    let turn = one_action("turn", r#"{"command":"effects.setParam","target":"selectedClips","params":{"param":"rotation","value":20,"merge":true}}"#);
    let mut s = demo(&data_dir(&[("turn", &turn)]));
    let clip = clips(&s, TrackKind::Video, 0)[0];
    s.state.selection = vec![clip];
    let drag =
        |s: &mut Session, value: i32| s.execute("effects.setParam", json!({"clip": clip.0, "param": "rotation", "value": value, "merge": true})).unwrap();
    drag(&mut s, 10);
    let (dragged, steps) = (Arc::clone(&s.project), s.history.undo.len());
    run(&mut s, "turn").unwrap();
    let ran = Arc::clone(&s.project);
    drag(&mut s, 30);
    assert_eq!(s.history.undo.len(), steps + 2, "the run and the next drag have their own undo steps");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *ran);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *dragged);
}

#[test]
fn a_run_during_an_automation_pass_is_an_undo_step_of_its_own() {
    let two = one_action("two", &format!(r#"{LABEL},{{"command":"clip.enable","target":"selectedClips"}}"#));
    let mut s = demo(&data_dir(&[("two", &two)]));
    s.state.selection = vec![clips(&s, TrackKind::Video, 0)[0]];
    s.execute("mixer.recordStart", json!({})).unwrap();
    let (before, steps) = (Arc::clone(&s.project), s.history.undo.len());
    run(&mut s, "two").unwrap();
    assert_eq!(s.history.undo.len(), steps + 1);
    s.execute("mixer.recordStop", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before);
}

/// Ids that would name a part of a later panel, or of another file, are refused from the first
/// version, so that no file accepted now stops loading later.
#[test]
fn reserved_ids_are_refused() {
    for id in ["search", "reload", "openFolder", "broken", "broken.mine"] {
        let why = file::ActionFile::parse(one_action(id, LABEL).as_bytes()).unwrap_err();
        assert!(why.contains(id), "{why}");
    }
    let files = [("a", "col"), ("b", "col.enabled"), ("c", "col.reset.more"), ("d", "col.other")].map(|(folder, id)| (folder, one_action(id, LABEL)));
    let files: Vec<(&str, &str)> = files.iter().map(|(folder, text)| (*folder, text.as_str())).collect();
    let list = listed(&mut demo(&data_dir(&files)));
    for (folder, loads) in [("a", true), ("b", false), ("c", false), ("d", true)] {
        assert_eq!(in_folder(&list, folder)["error"].is_null(), loads, "{folder}: {list:?}");
    }
}

#[cfg(unix)]
#[test]
fn links_out_of_the_folder_are_not_followed() {
    let good = one_action("linked", LABEL);
    let outside = data_dir(&[("linked", &good)]);
    let target = outside.join(FOLDER).join("linked");
    let dir = data_dir(&[]);
    std::os::unix::fs::symlink(&target, dir.join(FOLDER).join("a-folder-link")).unwrap();
    std::fs::create_dir_all(dir.join(FOLDER).join("b-file-link")).unwrap();
    std::os::unix::fs::symlink(target.join(FILE_NAME), dir.join(FOLDER).join("b-file-link").join(FILE_NAME)).unwrap();
    std::fs::create_dir_all(dir.join(FOLDER).join("c-hard-link")).unwrap();
    std::fs::hard_link(target.join(FILE_NAME), dir.join(FOLDER).join("c-hard-link").join(FILE_NAME)).unwrap();
    let list = listed(&mut demo(&dir));
    for linked in ["a-folder-link", "b-file-link", "c-hard-link"] {
        assert!(in_folder(&list, linked)["error"].as_str().is_some_and(|why| why.contains("link")), "{linked}: {list:?}");
    }
    // the folder itself
    let root = tmp_dir("custom-actions-root-link");
    std::os::unix::fs::symlink(outside.join(FOLDER), root.join(FOLDER)).unwrap();
    let list = demo(&root).execute("customActions.list", json!({})).unwrap();
    assert!(list["files"] == json!([]) && list["folderError"].as_str().is_some_and(|why| why.contains("link")), "{list}");
}

/// The first example of the guide loads and runs as written, and the guide lists every command.
#[test]
fn the_guide_matches_the_code() {
    let guide = include_str!("../../../docs/custom-actions.md");
    let example = guide.split("```json").nth(1).and_then(|rest| rest.split("```").next()).unwrap();
    let parsed = file::ActionFile::parse(example.as_bytes()).unwrap();
    let mut s = demo(&data_dir(&[("guide", example)]));
    s.state.selection = vec![clips(&s, TrackKind::Video, 1)[0]];
    run(&mut s, &parsed.id).unwrap();
    for command in file::ALLOWED_COMMANDS {
        assert!(guide.contains(&format!("`{command}`")), "the guide does not list {command}");
    }
}

#[test]
fn a_run_that_is_taken_back_does_not_stop_a_stabilizer_analysis() {
    let soften = r#"{"command":"effects.setParam","target":"selectedClips","params":{"effect":"warp_stabilizer","param":"smoothness","value":10}}"#;
    let fail = r#"{"command":"effects.apply","target":"selectedClips","params":{"effect":"no such effect"}}"#;
    let dir = data_dir(&[("fails", &one_action("fails", &format!("{soften},{fail}"))), ("works", &one_action("works", soften))]);
    let mut s = demo(&dir);
    let clip = clips(&s, TrackKind::Video, 0)[0];
    let applied = s.execute("effects.apply", json!({"clips": [clip.0], "effect": "warp_stabilizer"})).unwrap();
    let effect = applied["applied"][0]["index"].as_u64().unwrap() as usize;
    // as the Stabilize button leaves it while the analysis runs
    s.edit("Stabilize", |p, st| {
        let (_, it) = p.sequence_mut(st.active_sequence.unwrap()).unwrap().find_item_mut(clip).unwrap();
        it.effects[effect].param_mut("stabilize").unwrap().value = filmcraft_project::ParamValue::Bool(true);
        Ok(())
    })
    .unwrap();
    let job = crate::stabilizer::pending_for_test(&mut s, clip, effect, false, None, None);
    let stopped = |s: &Session| s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(std::sync::atomic::Ordering::Relaxed);
    s.state.selection = vec![clip];
    assert!(run(&mut s, "fails").is_err());
    // the next command polls the analyses
    listed(&mut s);
    assert!(!stopped(&s), "nothing was changed, so the analysis goes on");
    run(&mut s, "works").unwrap();
    assert!(stopped(&s), "a run that is kept stops the analysis its change made useless");
}

#[test]
fn after_a_frame_hold_the_next_step_gets_the_held_part() {
    let steps = format!(r#"{{"command":"clip.frameHold","target":"selectedVideoClips"}},{LABEL}"#);
    let mut s = demo(&data_dir(&[("hold", &one_action("hold", &steps))]));
    let clip = clips(&s, TrackKind::Video, 0)[0];
    let middle = {
        let (_, it) = s.active_sequence().unwrap().find_item(clip).unwrap();
        it.start.0 + it.duration.0 / 2
    };
    s.execute("playhead.set", json!({"time": middle})).unwrap();
    let label = |s: &Session, id: ClipId| s.active_sequence().unwrap().find_item(id).unwrap().1.label;
    let unheld = label(&s, clip);
    s.state.selection = vec![clip];
    run(&mut s, "hold").unwrap();
    let held = clips(&s, TrackKind::Video, 0)[1];
    assert!(s.active_sequence().unwrap().find_item(held).unwrap().1.frame_hold.is_some());
    assert_ne!(label(&s, held), unheld, "the held part is labelled");
    assert_eq!(label(&s, clip), unheld, "the part before it is not");
    assert_eq!(s.state.selection, vec![clip], "the run ends with the selection it began with");
}

#[test]
fn a_step_names_all_its_clips_at_once_where_the_command_takes_a_list() {
    let rename = one_action("rename", r#"{"command":"clip.rename","target":"selectedClips","params":{"name":"Take"}}"#);
    let mut s = demo(&data_dir(&[("rename", &rename)]));
    s.state.selection = clips(&s, TrackKind::Video, 0);
    let ran = run(&mut s, "rename").unwrap();
    assert_eq!(ran["commands"], 1, "{ran}");
    assert!(s.active_sequence().unwrap().tracks(TrackKind::Video)[0].items.iter().all(|i| i.name == "Take"));
}

/// A folder that cannot be looked at is not the same as no folder. (Unix: a path through a file is
/// an error other than "not found".)
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_is_reported() {
    let file = data_dir(&[]).join("a-file");
    std::fs::write(&file, "").unwrap();
    let list = demo(&file).execute("customActions.list", json!({})).unwrap();
    assert!(list["folderError"].as_str().is_some_and(|why| why.contains("cannot be read")), "{list}");

    // and a folder whose action.json may not be looked at does not read as empty
    use std::os::unix::fs::PermissionsExt;
    let dir = data_dir(&[("shut", &one_action("shut", LABEL))]);
    let shut = dir.join(FOLDER).join("shut");
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o600)).unwrap();
    // nothing is shut to the administrator, who may run the tests
    if std::fs::symlink_metadata(shut.join(FILE_NAME)).is_err() {
        let list = listed(&mut demo(&dir));
        let why = in_folder(&list, "shut")["error"].as_str().unwrap().to_string();
        assert!(why.contains("cannot be read"), "{why}");
    }
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// Auto-save writes what it was last told of, at its own times: the steps of a run that may still
/// be taken back are not told.
#[test]
fn auto_save_is_not_told_of_a_project_a_run_may_still_take_back() {
    let mut s = demo(&data_dir(&[]));
    s.start_autosave(crate::autosave::AutosaveConfig::new(tmp_dir("custom-actions-autosave"))).unwrap();
    let sent = |s: &Session| s.persistence.as_ref().and_then(|p| p.last_sent.clone()).unwrap();
    let before = sent(&s);
    s.uncommitted = Some(Vec::new());
    s.execute("edit.label", json!({"clips": [clips(&s, TrackKind::Video, 0)[0].0], "label": "Violet"})).unwrap();
    assert!(sent(&s) == before);
    s.uncommitted = None;
    s.sync_persistence();
    assert!(sent(&s) != before);
    s.shutdown();
}

/// Playback reads the last published project while it runs: the steps of a run that may still be
/// taken back are not published, and the run publishes what it keeps or gives back.
#[test]
fn playback_is_not_given_a_project_a_run_may_still_take_back() {
    let two = one_action("two", &format!(r#"{LABEL},{{"command":"effects.apply","target":"selectedClips","params":{{"effect":"no such effect"}}}}"#));
    let mut s = demo(&data_dir(&[("two", &two), ("one", &one_action("one", LABEL))]));
    let clip = clips(&s, TrackKind::Video, 0)[0];
    s.state.selection = vec![clip];
    let heard = |s: &Session| s.previews.live.project().unwrap();
    // a step of a run: a command that ends while the run can still be taken back
    let before = heard(&s);
    s.uncommitted = Some(Vec::new());
    s.execute("edit.label", json!({"clips": [clip.0], "label": "Mango"})).unwrap();
    assert!(!Arc::ptr_eq(&before, &s.project), "the premise: the step edited");
    assert!(Arc::ptr_eq(&heard(&s), &before), "the step's project is not published");
    s.uncommitted = None;
    // and the whole run, taken back or kept
    run(&mut s, "two").unwrap_err();
    assert!(Arc::ptr_eq(&heard(&s), &s.project), "after a failed run, the project it gave back");
    run(&mut s, "one").unwrap();
    assert!(Arc::ptr_eq(&heard(&s), &s.project), "after a run, its result");
}
