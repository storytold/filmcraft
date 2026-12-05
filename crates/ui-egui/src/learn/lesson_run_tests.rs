//! The test-only lesson driver (spec §7.8): every "Le Basic" and "Le Everything" lesson, started
//! from its checkpoint, finishes when each step's completion is performed the way the user would
//! (a command run through the app's command path, a tool picked, the playhead moved, a card's
//! Next pressed).
//! Skip is never used, so a lesson that finishes had every step completed.

use std::collections::BTreeMap;

use egui::{Event, Modifiers, PointerButton, pos2, vec2};
use egui_kittest::Harness;
use filmcraft_project::{ItemKind, MediaRef};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::lesson::{Done, Lesson, Session};
use super::tour::state_holds;
use crate::FilmcraftApp;

fn frames(h: &mut Harness<'_, FilmcraftApp>, n: usize) {
    for _ in 0..n {
        let ctx = h.ctx.clone();
        let mut input = std::mem::take(h.input_mut());
        eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut input);
        *h.input_mut() = input;
        h.step();
    }
}

fn ticks(seconds: f64) -> i64 {
    Tick::from_seconds_f64(seconds).0
}

/// The first clip (video tracks first) whose name starts with `prefix`.
fn clip(app: &FilmcraftApp, prefix: &str) -> Option<u64> {
    let seq = app.session.active_sequence()?;
    seq.video_tracks.iter().chain(&seq.audio_tracks).flat_map(|t| &t.items).find(|c| c.name.starts_with(prefix)).map(|c| c.id.0)
}

/// The title clip (a clip with graphic layers).
fn title(app: &FilmcraftApp) -> Option<u64> {
    let seq = app.session.active_sequence()?;
    seq.video_tracks.iter().flat_map(|t| &t.items).find(|c| c.graphic_layers().next().is_some()).map(|c| c.id.0)
}

/// Index of effect `effect` on clip `id`.
fn effect_index(app: &FilmcraftApp, id: u64, effect: &str) -> Option<usize> {
    let seq = app.session.active_sequence()?;
    let c = seq.all_tracks().flat_map(|t| &t.items).find(|c| c.id.0 == id)?;
    c.effects.iter().position(|e| e.effect == effect)
}

fn item(app: &FilmcraftApp, stem: &str) -> Option<u64> {
    app.session.project.items.iter().find(|(_, i)| i.name.starts_with(stem)).map(|(id, _)| id.0)
}

fn media_path(app: &FilmcraftApp, stem: &str) -> Option<String> {
    app.session.project.items.values().find(|i| i.name.starts_with(stem)).and_then(|i| match &i.kind {
        ItemKind::Media(m) => match &m.media {
            MediaRef::File { path } => Some(path.clone()),
            _ => None,
        },
        _ => None,
    })
}

/// Parameters for running command `id` in lesson `lesson`, as the panel or key would send them.
fn params_for(app: &FilmcraftApp, lesson: &str, id: &str, memo: &BTreeMap<&str, u64>, out: &std::path::Path) -> Value {
    let presenter = clip(app, "Presenter");
    let narration = clip(app, "Narration");
    let music = clip(app, "Music_Bed");
    let overlay = clip(app, "Overlay");
    let title = memo.get("title").copied().or_else(|| title(app));
    let first_style = app.session.project.text_styles.first().map(|s| s.id.0);
    match (lesson, id) {
        (_, "file.import") => json!({ "paths": [media_path(app, "Overlay")] }),
        (_, "file.newBin") => json!({ "name": "Sounds" }),
        (_, "project.moveToBin") => json!({ "items": [item(app, "Whoosh"), item(app, "Pop"), item(app, "Ding")], "bin": memo.get("bin") }),
        ("basic.timeline", "timeline.place") => json!({ "item": item(app, "Presenter"), "track": "V1", "time": 0 }),
        ("basic.music", "timeline.place") => json!({ "item": item(app, "Music_Bed"), "track": "A2", "time": 0 }),
        ("basic.sfx", "timeline.place") => json!({ "item": item(app, "Pop"), "track": "A3", "time": app.session.playhead().0 }),
        ("basic.overlay", "timeline.place") => json!({ "item": item(app, "Overlay"), "track": "V2", "time": ticks(1.0) }),
        (_, "timeline.razor") => json!({ "clip": presenter, "time": ticks(3.0) }),
        (_, "timeline.trim") => json!({ "clip": presenter, "edge": "out", "mode": "regular", "deltaFrames": -12 }),
        ("basic.music", "effects.setParam") => {
            json!({ "clip": music, "effect": music.and_then(|m| effect_index(app, m, "volume")), "param": "level", "value": -14.0 })
        }
        ("basic.music", "sequence.applyAudioTransition") => json!({ "clip": music, "edge": "in" }),
        ("basic.overlay", "effects.setParam") if memo.contains_key("scaled") => {
            json!({ "clip": overlay, "effect": "motion", "param": "position", "value": [900.0, 200.0] })
        }
        ("basic.overlay", "effects.setParam") => json!({ "clip": overlay, "effect": "motion", "param": "scale", "value": 50.0 }),
        (_, "captions.add") => json!({ "text": "Welcome to FilmCraft.", "seconds": 0.0 }),
        (_, "captions.setStyle") => json!({ "track": "C1", "color": "#ffd400" }),
        (_, "textStyle.create") => json!({ "name": "Bold Yellow", "from": { "captionTrack": "C1" } }),
        (_, "graphics.newText") => json!({ "text": "My Title", "time": ticks(5.0), "seconds": 3.0, "track": 2 }),
        ("everything.captions.styles", "textStyle.rename") => json!({ "id": first_style, "name": "Lower Third" }),
        ("everything.captions.styles", "textStyle.duplicate") => json!({ "id": first_style }),
        (_, "textStyle.delete") => json!({ "id": memo.get("style") }),
        (_, "textStyle.unlink") => json!({ "captionTrack": "C1" }),
        (_, "textStyle.export" | "textStyle.import") => json!({ "path": out.join("styles.json").to_string_lossy() }),
        (_, "textStyle.apply") => json!({ "id": memo.get("style"), "clip": title }),
        (_, "textStyle.redefine") => json!({ "id": memo.get("style"), "from": { "clip": title } }),
        (_, "textStyle.update") => json!({ "id": memo.get("style"), "size": 80.0 }),
        (_, "graphics.set") => json!({ "clip": title, "props": { "font": "Inter Variable", "font_style": "Regular" } }),
        (_, "graphics.setFontAxis") => json!({ "clip": title, "tag": "wght", "value": 700.0 }),
        ("basic.speed", "clip.speedDuration") => json!({ "speed": 200.0 }),
        ("basic.pitch", "effects.apply") => json!({ "clips": [narration], "effect": "pitch_shifter" }),
        ("basic.pitch", "effects.setParam") => {
            json!({ "clip": narration, "effect": narration.and_then(|n| effect_index(app, n, "pitch_shifter")), "param": "semitones", "value": 3.0 })
        }
        ("everything.audio.pitch", "effects.apply") => json!({ "clips": [narration], "effect": "pitch_shifter" }),
        ("everything.audio.pitch", "effects.setParam") => {
            json!({ "clip": narration, "effect": narration.and_then(|n| effect_index(app, n, "pitch_shifter")), "value": 3.0 })
        }
        ("basic.pitch", "clip.speedDuration") => json!({ "clips": [narration], "speed": 120.0, "maintainPitch": true }),
        (_, "export.queue.add") => json!({ "path": out.join("My First Edit.mp4").to_string_lossy(), "start": false }),
        ("basic.keyframes", "effects.toggleAnimation" | "effects.addKeyframe") => json!({ "clip": title, "effect": "motion", "param": "position" }),
        ("basic.keyframes", "effects.setParam") => json!({ "clip": title, "effect": "opacity", "param": "opacity", "value": 50.0 }),
        ("basic.keyframes", "effects.setInterpolation") => json!({ "clip": title, "effect": "motion", "param": "position", "mediaTime": 0 }),
        (_, "clip.audioGain") => json!({ "clips": [music], "db": -14.0 }),
        (_, "file.exportMedia") => json!({ "path": out.join("My First Edit now.mp4").to_string_lossy() }),
        _ => json!({}),
    }
}

/// The selection a `selection_non_empty` step asks for, in lesson `lesson`.
fn select_for(app: &FilmcraftApp, lesson: &str) -> Value {
    let name = match lesson {
        "basic.pitch" | "everything.audio.pitch" => "Narration",
        "basic.overlay" => "Overlay",
        _ => "Presenter",
    };
    json!({ "clips": [clip(app, name)] })
}

/// Pick the alternative of `done` the driver performs: alternative `pick` of an `any`, else the
/// first one that is not Next.
fn action(done: &Done, pick: Option<usize>) -> Done {
    match done {
        Done::Any(v) => match pick {
            Some(k) => v.get(k).cloned().unwrap_or_else(|| panic!("no alternative {k} in {done:?}")),
            None => v.iter().find(|d| **d != Done::Next).or(v.first()).cloned().unwrap_or(Done::Next),
        },
        d => d.clone(),
    }
}

/// What a user does just before running command `cmd` in `lesson`, as the step text tells them
/// (move the playhead, load the source monitor, select the clip).
fn prepare(h: &mut Harness<'_, FilmcraftApp>, lesson: &str, cmd: &str, params: &Value) {
    let app = h.state();
    let param = params["param"].as_str().unwrap_or("");
    let pre: Vec<(&str, Value)> = match (lesson, cmd, param) {
        ("basic.keyframes", "effects.toggleAnimation", "position") => vec![("playhead.start", json!({}))],
        ("basic.keyframes", "effects.toggleAnimation" | "effects.addKeyframe", "scale") => vec![("playhead.set", json!({ "seconds": 1.0 }))],
        ("basic.keyframes", "effects.setParam", _) => vec![("playhead.set", json!({ "seconds": 2.0 }))],
        (_, "source.overwrite" | "source.insert", _) => vec![("source.open", json!({ "item": item(app, "Presenter") })), ("playhead.start", json!({}))],
        (_, "sequence.addEdit", _) => vec![("playhead.set", json!({ "seconds": 3.0 }))],
        (_, "clip.audioGain", _) => vec![("timeline.select", json!({ "clips": [clip(app, "Music_Bed")] }))],
        _ => vec![],
    };
    for (c, p) in pre {
        invoke(h, c, p);
        frames(h, 1);
    }
}

fn click(h: &mut Harness<'_, FilmcraftApp>, id: &str) {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id} on screen"));
    let pos = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.event(Event::PointerMoved(pos));
    frames(h, 1);
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        frames(h, 1);
    }
}

fn invoke(h: &mut Harness<'_, FilmcraftApp>, id: &str, params: Value) -> Value {
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, id, params.clone()).unwrap_or_else(|e| panic!("{id} {params}: {e}"))
}

/// Run `lesson` to the end; `pick` = (step, alternative) chooses which `any` branch that step takes.
fn run_lesson(lesson: &Lesson, pick: Option<(usize, usize)>) {
    let dir = tempfile::tempdir().unwrap();
    let mut session = filmcraft_engine::Session::default();
    session.prefs_path = Some(dir.path().join("preferences.json"));
    let app = FilmcraftApp::new(session);
    let mut h = Harness::builder().with_size(vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        app
    });
    frames(&mut h, 2);
    invoke(&mut h, "learn.start", json!({ "lesson": lesson.id }));
    frames(&mut h, 3);
    let mut memo: BTreeMap<&str, u64> = BTreeMap::new();
    for (i, step) in lesson.steps.iter().enumerate() {
        let id = &lesson.id;
        let at = h.state().learn.as_ref().map(|t| t.step());
        assert_eq!(at, Some(i), "{id}: on step {i}");
        assert!(!state_holds(&step.done, h.state()), "{id} step {i}: its check already holds, so it could never complete");
        if step.target.is_some() {
            frames(&mut h, 4);
            let tour = h.state().learn.as_ref().unwrap_or_else(|| panic!("{id}: the tour ended at step {i}"));
            assert!(tour.target_rect().is_some(), "{id} step {i}: target {:?} was not found", step.target);
        }
        let choice = pick.filter(|(s, _)| *s == i).map(|(_, k)| k);
        match action(&step.done, choice) {
            Done::Next => click(&mut h, "learn.card.next"),
            Done::Command { id: cmd, params } => {
                let mut p = params_for(h.state(), id, &cmd, &memo, dir.path());
                if let (Some(Value::Object(want)), Value::Object(got)) = (params, &mut p) {
                    for (k, v) in want {
                        got.insert(k, v);
                    }
                }
                // Opacity is its own effect; Position and Scale are Motion's
                if p["param"] == "opacity" {
                    p["effect"] = json!("opacity");
                }
                prepare(&mut h, id, &cmd, &p);
                // the Export button runs file.exportMedia on the session (the menu item only opens the page)
                let r = if cmd == "file.exportMedia" {
                    h.state_mut().session.execute(&cmd, p.clone()).unwrap_or_else(|e| panic!("{cmd} {p}: {e}"))
                } else if cmd == "sequence.normalizeMixTrack" {
                    // the menu item opens its dialog; OK runs the command
                    invoke(&mut h, &cmd, p);
                    frames(&mut h, 3);
                    click(&mut h, "normalizeMix.ok");
                    Value::Null
                } else {
                    invoke(&mut h, &cmd, p)
                };
                if cmd == "effects.setParam" {
                    memo.insert("scaled", 1);
                }
                for (key, name) in [("clip", "title"), ("id", "style"), ("bin", "bin")] {
                    if let Some(v) = r[key].as_u64() {
                        memo.insert(name, v);
                    }
                }
            }
            Done::Tool(t) => {
                let tool = crate::state::Tool::from_name(&t).unwrap_or_else(|| panic!("unknown tool {t}"));
                invoke(&mut h, &format!("tool.{}", tool_command(tool)), json!({}));
            }
            Done::Workspace(w) => {
                invoke(&mut h, &format!("window.workspace.{w}"), json!({}));
            }
            Done::PanelVisible(p) => {
                let kind = crate::dock::PanelKind::from_name(&p).unwrap_or_else(|| panic!("unknown panel {p}"));
                h.state_mut().show_panel(kind);
            }
            Done::SelectionNonEmpty => {
                let p = select_for(h.state(), id);
                invoke(&mut h, "timeline.select", p);
            }
            Done::PlayheadInRange { from, to } => {
                invoke(&mut h, "playhead.set", json!({ "seconds": (from + to) / 2.0 }));
            }
            Done::Any(_) => panic!("{id} step {i}: nested `any` is not supported by the driver"),
        }
        frames(&mut h, 3);
        if *id == "basic.keyframes" && matches!(&step.done, Done::Command { id: c, .. } if c == "effects.setParam") {
            // the plain Opacity edit made a real keyframe because the stopwatch was on (no `keyframe: true`)
            let app = h.state();
            let t = memo.get("title").copied().or_else(|| title(app)).expect("the title clip");
            let seq = app.session.active_sequence().expect("a sequence");
            let c = seq.all_tracks().flat_map(|tr| &tr.items).find(|c| c.id.0 == t).expect("the title on the timeline");
            let n = c.effect("opacity").and_then(|e| e.param("opacity")).map_or(0, |p| p.keyframes.len());
            assert!(n >= 2, "basic.keyframes: the title's Opacity has {n} keyframes, expected 2");
        }
        if i + 1 < lesson.steps.len() {
            let at = h.state().learn.as_ref().map(|t| t.step());
            assert_eq!(at, Some(i + 1), "{id}: step {i} ({:?}) did not complete", step.done);
        }
    }
    assert!(h.state().learn.is_none(), "{}: the tour is still running after its last step", lesson.id);
    assert!(h.state().learn_state.progress.done.contains(&lesson.id), "{}: the lesson was not recorded as done", lesson.id);
}

/// The `tool.*` command for a tool (its Debug name with a lower-case first letter).
fn tool_command(tool: crate::state::Tool) -> String {
    let n = format!("{tool:?}");
    let mut c = n.chars();
    c.next().map(|f| f.to_ascii_lowercase().to_string() + c.as_str()).unwrap_or_default()
}

/// Run each lesson to the end, then every other branch of each `any` step, each in a fresh run.
fn drive_all(lessons: &[Lesson]) {
    for lesson in lessons {
        run_lesson(lesson, None);
        for (i, step) in lesson.steps.iter().enumerate() {
            if let Done::Any(v) = &step.done {
                let first = v.iter().position(|d| *d != Done::Next).unwrap_or(0);
                for k in (0..v.len()).filter(|k| *k != first) {
                    run_lesson(lesson, Some((i, k)));
                }
            }
        }
    }
}

fn session_lessons(session: Session) -> Vec<Lesson> {
    super::load_all().unwrap().into_iter().filter(|l| l.session == session).collect()
}

#[test]
fn every_basic_lesson_completes_when_driven() {
    let lessons = session_lessons(Session::Basic);
    // spec §7.5: lessons 1–13 plus 8b
    assert!(lessons.len() >= 14, "only {} Le Basic lessons", lessons.len());
    drive_all(&lessons);
}

#[test]
fn every_everything_lesson_completes_when_driven() {
    let lessons = session_lessons(Session::Everything);
    assert!(!lessons.is_empty(), "no Le Everything lessons");
    drive_all(&lessons);
}
