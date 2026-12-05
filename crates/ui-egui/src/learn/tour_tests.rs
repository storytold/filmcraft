use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

use super::{Tour, lesson};
use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};
use crate::state::Tool;

fn lesson_with(steps: &str) -> lesson::Lesson {
    lesson::parse("test", &format!("id='t'\nsession='basic'\norder=1\ntitle='t'\n{steps}")).unwrap()
}

/// The demo project open in a harness, with the given tour running.
fn harness(steps: &str, setup: impl FnOnce(&mut FilmcraftApp, &egui::Context)) -> Harness<'static, FilmcraftApp> {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let mut app = FilmcraftApp::new(session);
    let ctx = egui::Context::default();
    crate::framework::install_headless(&ctx);
    setup(&mut app, &ctx);
    app.session.take_executed();
    app.learn = Some(Tour::start(&lesson_with(steps)));
    let mut h = Harness::builder().with_size(vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        app
    });
    frames(&mut h, 2);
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

fn step_of(h: &Harness<'_, FilmcraftApp>) -> Option<usize> {
    h.state().learn.as_ref().map(Tour::step)
}

const RAZOR: &str = "[[step]]\ntarget='tools.Razor'\ntext='Razor'\ndone={tool='razor'}\n[[step]]\ntext='end'\ndone='next'\n";

#[test]
fn razor_step_completes_by_shortcut_and_by_menu() {
    let mut h = harness(RAZOR, |_, _| {});
    assert_eq!(step_of(&h), Some(0));
    h.key_press(egui::Key::C);
    frames(&mut h, 3);
    assert_eq!(h.state().ui.tool, Tool::Razor, "C picks the Razor");
    assert_eq!(step_of(&h), Some(1), "the shortcut advanced the step");

    let mut h = harness(RAZOR, |_, _| {});
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "tool.razor", json!({})).unwrap();
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(1), "the menu command advanced the step");
}

/// A completion that waits for a UI command id (not an engine command) sees it run from a menu.
#[test]
fn ui_command_completion_sees_menu_invocations() {
    let mut h = harness("[[step]]\ntext='t'\ndone={command='tool.razor'}\n[[step]]\ntext='end'\ndone='next'\n", |_, _| {});
    frames(&mut h, 3);
    assert_eq!(step_of(&h), Some(0), "nothing ran yet");
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "tool.razor", json!({})).unwrap();
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(1));
}

#[test]
fn closed_panel_is_revealed() {
    let steps = "[[step]]\ntarget='panel.EffectControls'\nreveal={panel='Effect Controls'}\ntext='t'\ndone='next'\n";
    let mut h = harness(steps, |app, ctx| {
        crate::menus::invoke(app, ctx, "window.closePanel", json!({"panel": "Effect Controls"})).unwrap();
        assert!(!app.ui.dock.is_visible(PanelKind::EffectControls), "closed before the step");
    });
    frames(&mut h, 2);
    assert!(h.state().ui.dock.is_visible(PanelKind::EffectControls), "the step opened the panel");
    assert!(rect(&h, "panel.EffectControls").is_some(), "and it is drawn");
    assert!(h.state().learn.as_ref().is_some_and(|t| t.target_rect().is_some()), "the tour points at it");
}

#[test]
fn missing_target_offers_skip_and_never_blocks() {
    let mut h = harness("[[step]]\ntarget='nope.nope'\ntext='t'\ndone='next'\n[[step]]\ntext='end'\ndone='next'\n", |_, _| {});
    assert!(rect(&h, "learn.card.skip").is_some(), "Skip is always offered");
    frames(&mut h, 32);
    assert!(h.state().learn.as_ref().is_some_and(Tour::target_missing), "gives up looking");
    assert!(rect(&h, "learn.card.skip").is_some());
    click(&mut h, "learn.card.skip");
    assert_eq!(step_of(&h), Some(1), "Skip advanced");
}

#[test]
fn tour_does_not_execute_commands() {
    let mut h = harness("[[step]]\ntext='a'\ndone='next'\n[[step]]\ntext='b'\ndone='next'\n[[step]]\ntext='c'\ndone='next'\n", |_, _| {});
    let journal = h.state().session.journal.len();
    let revision = h.state().session.revision;
    for want in 1..3 {
        click(&mut h, "learn.card.next");
        assert_eq!(step_of(&h), Some(want));
    }
    assert_eq!(h.state().learn.as_ref().map(Tour::commands_seen), Some(0), "no command ran while only Next was pressed");
    click(&mut h, "learn.card.next");
    assert!(h.state().learn.is_none(), "the last Next ends the lesson");
    assert!(h.state().session.executed.is_empty());
    assert_eq!(h.state().session.journal.len(), journal);
    assert_eq!(h.state().session.revision, revision, "the project is untouched");
}

#[test]
fn back_returns_and_exit_ends_the_tour() {
    let mut h = harness("[[step]]\ntext='a'\ndone='next'\n[[step]]\ntext='b'\ndone='next'\n", |_, _| {});
    click(&mut h, "learn.card.next");
    assert_eq!(step_of(&h), Some(1));
    click(&mut h, "learn.card.back");
    assert_eq!(step_of(&h), Some(0));
    click(&mut h, "learn.card.exit");
    assert!(h.state().learn.is_none());
}

#[test]
fn playhead_in_range_completes_when_the_playhead_moves_into_it() {
    let mut h = harness("[[step]]\ntext='t'\ndone={playhead_in_range=[1, 2]}\n[[step]]\ntext='end'\ndone='next'\n", |_, _| {});
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(0), "the playhead starts outside the range");
    h.state_mut().session.execute("playhead.set", json!({"seconds": 1.5})).unwrap();
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(1));
}

#[test]
fn target_in_floating_window_is_found() {
    let steps = "[[step]]\ntarget='panel.Info'\nreveal={panel='Info'}\ntext='t'\ndone='next'\n";
    let mut h = harness(steps, |app, ctx| {
        app.show_panel(PanelKind::Info);
        crate::menus::invoke(app, ctx, "window.floatPanel", json!({"panel": "Info", "rect": [300, 200, 420, 320]})).unwrap();
    });
    frames(&mut h, 3);
    assert!(!h.state().ui.dock.is_docked(PanelKind::Info), "Info floats");
    let found = h.state().learn.as_ref().and_then(Tour::target_window).expect("found the floating panel");
    let card = rect(&h, "learn.card").expect("card drawn");
    match found {
        // in another OS window its rect is in that window's coordinates: the card is centred
        Some(_) => assert!(card.contains(h.ctx.content_rect().center()), "the card is centred in the main window"),
        // drawn in the main window (headless): the card sits beside it
        None => {
            let target = h.state().learn.as_ref().and_then(Tour::target_rect).expect("target rect");
            assert!(!card.intersects(target), "the card sits beside the floating target, not over it");
        }
    }
}

#[test]
fn workspace_reveal_is_not_saved_and_is_undone_on_exit() {
    let steps = "[[step]]\ntarget='nope.nope'\nreveal={workspace='Color'}\ntext='t'\ndone='next'\n";
    let stored = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let before = "Editing";
    let mut h = harness(steps, |app, _| {
        app.show_workspace(before);
        *stored.borrow_mut() = app.workspaces.current.clone();
    });
    let stored = stored.borrow().clone();
    assert_ne!(stored, "Color");
    frames(&mut h, 2);
    assert_eq!(h.state().ui.workspace, "Color", "the reveal switched workspace");
    assert_eq!(h.state().workspaces.current, stored, "but did not record it as the one in use");
    click(&mut h, "learn.card.exit");
    assert!(h.state().learn.is_none());
    assert_eq!(h.state().ui.workspace, before, "exit put the user's workspace back");
    assert_eq!(h.state().workspaces.current, stored);
}

#[test]
fn a_check_already_true_waits_for_a_fresh_change() {
    let mut h = harness(RAZOR, |app, ctx| {
        crate::menus::invoke(app, ctx, "tool.razor", json!({})).unwrap();
    });
    frames(&mut h, 3);
    assert_eq!(h.state().ui.tool, Tool::Razor);
    assert_eq!(step_of(&h), Some(0), "already holding the Razor does not complete the step");
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "tool.selection", json!({})).unwrap();
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(0));
    crate::menus::invoke(h.state_mut(), &ctx, "tool.razor", json!({})).unwrap();
    frames(&mut h, 2);
    assert_eq!(step_of(&h), Some(1), "picking it again does");
}
