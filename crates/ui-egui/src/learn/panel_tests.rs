use std::path::{Path, PathBuf};

use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::{Value, json};

use super::{Progress, Tour, lesson};
use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};

const LESSON: &str = "basic.welcome";

/// The demo project saved as `<dir>/mine.fcproj`, with preferences (workspaces, progress) in `dir`.
fn harness(dir: &Path) -> Harness<'static, FilmcraftApp> {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    session.execute("file.saveAs", json!({"path": dir.join("mine.fcproj").to_string_lossy()})).unwrap();
    session.prefs_path = Some(dir.join("preferences.json"));
    let mut app = FilmcraftApp::new(session);
    app.learn_state.offer_notice = true;
    let mut h = Harness::builder().with_size(vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        app
    });
    frames(&mut h, 3);
    h
}

fn frames(h: &mut Harness<'_, FilmcraftApp>, n: usize) {
    for _ in 0..n {
        let ctx = h.ctx.clone();
        let mut input = std::mem::take(h.input_mut());
        eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut input);
        *h.input_mut() = input;
        h.step();
    }
}

fn rect(h: &Harness<'_, FilmcraftApp>, id: &str) -> Option<Rect> {
    h.state().auto.find(id).map(|e| Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])))
}

fn click(h: &mut Harness<'_, FilmcraftApp>, id: &str) {
    let pos = rect(h, id).unwrap_or_else(|| panic!("missing {id}")).center();
    h.event(Event::PointerMoved(pos));
    frames(h, 1);
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        frames(h, 1);
    }
    frames(h, 2);
}

fn invoke(h: &mut Harness<'_, FilmcraftApp>, id: &str, params: Value) -> Result<Value, String> {
    let ctx = h.ctx.clone();
    let r = crate::menus::invoke(h.state_mut(), &ctx, id, params);
    frames(h, 3);
    r
}

fn workspaces_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join(crate::dock::WORKSPACES_FILE)).unwrap_or_default()
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().to_path_buf();
    (t, p)
}

#[test]
fn cancel_on_unsaved_prompt_aborts() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    let c = h.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    h.state_mut().session.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
    invoke(&mut h, "edit.label.yellow", json!({})).unwrap();
    assert!(h.state().session.is_dirty());
    let (path, workspace, revision) = (h.state().session.path.clone(), h.state().ui.workspace.clone(), h.state().session.revision);

    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    assert!(h.state().ui.clip_dialog.as_ref().is_some_and(|d| d.command == "learn.start"), "the save prompt is asked");
    assert!(h.state().learn.is_none(), "no tour before the answer");
    click(&mut h, "startLesson.cancel");

    let app = h.state();
    assert!(app.ui.clip_dialog.is_none());
    assert!(app.learn.is_none() && app.learn_state.home.is_none(), "Cancel started nothing");
    assert_eq!(app.session.path, path);
    assert_eq!(app.ui.workspace, workspace);
    assert!(app.session.is_dirty(), "the changes are still unsaved");
    assert_eq!(app.session.revision, revision);
}

#[test]
fn exit_restores_project_and_workspace() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    h.state_mut().set_workspace("Color");
    frames(&mut h, 2);
    let (path, workspace, dock) = (h.state().session.path.clone(), h.state().ui.workspace.clone(), h.state().ui.dock.clone());
    assert!(path.is_some());

    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    assert!(h.state().learn.is_some(), "the tour runs");
    assert_ne!(h.state().session.path, path, "the demo replaced the user's project");
    assert_ne!(h.state().ui.workspace, workspace, "the lesson's workspace is shown");
    assert!(h.state().ui.dock.contains(&PanelKind::Learn), "with the Learn panel");

    click(&mut h, "learn.card.exit");
    let app = h.state();
    assert!(app.learn.is_none() && app.learn_state.home.is_none());
    assert_eq!(app.session.path, path, "the user's project is open again");
    assert_eq!(app.ui.workspace, workspace);
    assert_eq!(app.ui.dock, dock, "the layout is the one before the tour");
    assert!(!app.ui.dock.contains(&PanelKind::Learn));
}

/// A lesson whose step opens a closed panel (a layout change made by the tour).
fn panel_reveal() -> lesson::Lesson {
    lesson::parse(
        "t",
        "id='t'\nsession='basic'\norder=1\ntitle='t'\n[[step]]\ntarget='panel.EffectControls'\nreveal={panel='Effect Controls'}\ntext='t'\ndone='next'\n",
    )
    .unwrap()
}

/// Close Effect Controls (a user change, remembered) and return the remembered bytes.
fn close_effect_controls(h: &mut Harness<'_, FilmcraftApp>, dir: &Path) -> Vec<u8> {
    invoke(h, "window.closePanel", json!({"panel": "Effect Controls"})).unwrap();
    assert!(!h.state().ui.dock.contains(&PanelKind::EffectControls));
    h.state_mut().remember_layout();
    workspaces_bytes(dir)
}

/// Run the panel-reveal step until it opened the closed Effect Controls panel.
fn reveal_a_panel(h: &mut Harness<'_, FilmcraftApp>) {
    h.state_mut().learn = Some(Tour::start(&panel_reveal()));
    frames(h, 3);
    assert!(h.state().ui.dock.contains(&PanelKind::EffectControls), "the step revealed the panel");
}

#[test]
fn workspaces_json_untouched_by_tour() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    let before = close_effect_controls(&mut h, &dir);
    assert!(!before.is_empty(), "the layout in use is remembered");

    // the full flow: Learn added to Learning, a panel reveal, exit
    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    assert!(h.state().ui.dock.contains(&PanelKind::Learn));
    reveal_a_panel(&mut h);
    assert_eq!(workspaces_bytes(&dir), before, "nothing written while the tour runs");
    click(&mut h, "learn.card.exit");
    h.state_mut().remember_layout();
    assert_eq!(workspaces_bytes(&dir), before, "exit wrote nothing the tour changed");

    // a panel reveal outside a Learn start, then the app closes mid-tour
    assert!(!h.state().ui.dock.contains(&PanelKind::EffectControls), "exit undid the reveal");
    reveal_a_panel(&mut h);
    eframe::App::on_exit(h.state_mut());
    assert_eq!(workspaces_bytes(&dir), before, "closing mid-tour saved no tour change");
}

#[test]
fn app_close_during_a_learn_tour_writes_nothing() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    h.state_mut().remember_layout();
    let before = workspaces_bytes(&dir);
    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    assert!(h.state().learn.is_some());
    eframe::App::on_exit(h.state_mut());
    assert_eq!(workspaces_bytes(&dir), before);
}

/// Move the running tour past its first step with the card's Next.
fn advance(h: &mut Harness<'_, FilmcraftApp>) -> usize {
    click(h, "learn.card.next");
    let step = h.state().learn.as_ref().map(Tour::step).unwrap();
    assert!(step > 0, "the tour moved on");
    step
}

#[test]
fn progress_persists_and_continue_restarts_the_lesson() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    let step = advance(&mut h);
    click(&mut h, "learn.card.exit");

    let saved = Progress::load_in(&dir);
    assert_eq!(saved.current, Some((LESSON.to_string(), step)), "the lesson left part way is kept on disk");

    // a new launch with the same data directory offers it; Continue starts it from its first
    // step, which is the step the freshly opened checkpoint matches
    let mut h = harness(&dir);
    assert_eq!(h.state().learn_state.progress, saved);
    invoke(&mut h, "learn.continue", json!({})).unwrap();
    let app = h.state();
    assert_eq!(app.learn.as_ref().map(|t| (t.lesson().id.clone(), t.step())), Some((LESSON.to_string(), 0)));
    assert!(!app.session.is_dirty(), "the demo project is the checkpoint as opened");
    assert!(!app.ui.status.is_empty(), "the user is told why the lesson starts over");
}

#[test]
fn reset_demo_returns_the_tour_to_the_first_step() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    advance(&mut h);
    // an edit to the demo project (the checkpoint has no clips: a new item is an edit any project takes)
    h.state_mut().session.execute("file.newCountingLeader", json!({})).unwrap();
    assert!(h.state().session.is_dirty());

    click(&mut h, "learn.reset_demo");
    let app = h.state();
    assert_eq!(app.learn.as_ref().map(|t| (t.lesson().id.clone(), t.step())), Some((LESSON.to_string(), 0)), "back to the first step");
    assert!(!app.session.is_dirty(), "the demo project is the checkpoint again");
    assert_eq!(app.learn_state.progress.current, Some((LESSON.to_string(), 0)));
    assert!(app.learn_state.home.is_some(), "still in the tour");
}

#[test]
fn corrupt_progress_file_loads_default() {
    let (_t, dir) = tmp();
    let path = Progress::path_in(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ not json \xff").unwrap();
    assert_eq!(Progress::load_in(&dir), Progress::default());
    let h = harness(&dir);
    assert_eq!(h.state().learn_state.progress, Progress::default());
}

#[test]
fn help_menu_opens_learn_panel() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    assert!(!h.state().ui.dock.contains(&PanelKind::Learn));
    assert!(crate::menus::menu_items(h.state()).iter().any(|i| i.id == "help.learn" && i.path == ["Help"]), "Help lists it");
    invoke(&mut h, "help.learn", json!({})).unwrap();
    assert!(h.state().ui.dock.is_visible(PanelKind::Learn));
    let basic = rect(&h, "learn.session.basic").expect("the panel is drawn");
    assert!(rect(&h, &format!("learn.lesson.{LESSON}")).is_some(), "it lists the lessons");
    assert!(h.ctx.memory(|m| m.focused().is_some()), "focus moved into the panel");
    assert!(basic.is_positive());
}

#[test]
fn first_launch_notice_dismisses_for_good() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    assert!(rect(&h, "learn.notice").is_some(), "shown on a first launch");
    click(&mut h, "learn.notice.dismiss");
    assert!(rect(&h, "learn.notice").is_none());
    let h = harness(&dir);
    assert!(rect(&h, "learn.notice").is_none(), "not shown again on the next launch");
}

/// A project the user opens mid-tour is theirs: leaving the tour (or quitting the app) mid-tour
/// leaves it open with its unsaved changes, instead of closing it or reopening the old one.
#[test]
fn leaving_the_tour_keeps_a_project_opened_mid_tour() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    let other = dir.join("other.fcproj").to_string_lossy().into_owned();
    let mine = h.state().session.path.clone().unwrap();
    let s = &mut h.state_mut().session;
    s.execute("file.saveAs", json!({"path": other})).unwrap();
    s.execute("file.saveAs", json!({"path": mine})).unwrap();

    for quit in [false, true] {
        invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
        assert!(h.state().learn.is_some(), "the tour runs");
        h.state_mut().session.execute("file.open", json!({"path": other})).unwrap();
        let s = &mut h.state_mut().session;
        let c = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
        s.execute("edit.label.yellow", json!({})).unwrap();
        let epoch = s.document_epoch;
        if quit {
            super::panel::close_for_exit(h.state_mut());
        } else {
            click(&mut h, "learn.card.exit");
        }
        let app = h.state();
        assert!(app.learn.is_none() && app.learn_state.home.is_none(), "the tour is over");
        assert_eq!(app.session.path.as_deref(), Some(other.as_str()), "the user's project is still open (quit: {quit})");
        assert_eq!(app.session.document_epoch, epoch, "and was not reopened");
        assert!(app.session.is_dirty(), "with its unsaved changes, for saving or recovery");
        h.state_mut().session.execute("file.save", json!({})).unwrap();
        h.state_mut().session.execute("file.open", json!({"path": mine})).unwrap();
    }
}

/// An unchanged untitled project open when the tour starts is put back when it ends.
#[test]
fn leaving_the_tour_puts_back_an_untitled_project() {
    let (_t, dir) = tmp();
    let mut h = harness(&dir);
    h.state_mut().session.execute("file.openDemoProject", json!({})).unwrap();
    frames(&mut h, 2);
    let items = h.state().session.project.items.len();
    assert!(h.state().session.path.is_none() && items > 0 && !h.state().session.is_dirty());
    invoke(&mut h, "learn.start", json!({"lesson": LESSON})).unwrap();
    click(&mut h, "learn.card.exit");
    let app = h.state();
    assert!(app.session.path.is_none());
    assert_eq!(app.session.project.items.len(), items, "the untitled project is back, not an empty one");
    assert!(!app.session.is_dirty());
}
