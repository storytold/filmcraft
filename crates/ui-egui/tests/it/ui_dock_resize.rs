//! Shared pane resizing in the full application, including application shortcut ownership.

use egui::{Event, Key, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_engine::project_panel::ViewMode;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::dock::PanelKind;
use filmcraft_ui_egui::panels::project::BinTab;
use filmcraft_ui_egui::theme::ThemeKind;
use serde_json::json;

fn step(h: &mut Harness<'_, FilmcraftApp>) {
    h.step();
    assert!(h.state().ui_error.is_none(), "the app caught a UI panic: {:?}", h.state().ui_error);
}

fn frames(h: &mut Harness<'_, FilmcraftApp>, count: usize) {
    for _ in 0..count {
        step(h);
    }
}

fn snapshots(h: &mut Harness<'_, FilmcraftApp>, directory: Option<&std::path::Path>, phase: &str) {
    let Some(directory) = directory else { return };
    std::fs::create_dir_all(directory).unwrap();
    for (name, theme) in [("dark", ThemeKind::Dark), ("medium", ThemeKind::Medium), ("light", ThemeKind::Light)] {
        let ctx = h.ctx.clone();
        h.state_mut().set_theme(&ctx, theme);
        frames(h, 3);
        h.render().unwrap().save(directory.join(format!("filmcraft-{phase}-{name}.png"))).unwrap();
    }
    let ctx = h.ctx.clone();
    h.state_mut().set_theme(&ctx, ThemeKind::Dark);
    frames(h, 3);
}

/// The drawn width of the Project panel, the first child of the tests' split, after the layout
/// change has been drawn.
fn first_size(h: &mut Harness<'_, FilmcraftApp>) -> f32 {
    frames(h, 2);
    h.state().auto.find("panel.Project").unwrap().rect[2]
}

fn assert_near(value: f32, expected: f32) {
    assert!((value - expected).abs() < 0.5, "{value} is not {expected}");
}

#[test]
fn focused_dock_resize_owns_arrows_and_keeps_pointer_dragging() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let app = FilmcraftApp::new(session);
    // Opt in to GPU snapshots while the ordinary test remains headless and renderer-independent.
    let directory = std::env::var_os("CRAFT_UI_PANES_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    let mut builder = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000);
    if directory.is_some() {
        builder = builder.wgpu();
    }
    let mut h = builder.build_eframe(move |_| app);
    frames(&mut h, 4);
    snapshots(&mut h, directory.as_deref(), "workspace");
    h.state_mut().ui.focused = PanelKind::Timeline;
    h.state_mut().ui.dock = craft_ui::docking::Layout {
        root: Some(craft_ui::docking::Node::Split {
            axis: craft_ui::layout::SplitAxis::Horizontal,
            size: craft_ui::layout::SplitSize::FixedFirst(400.0),
            first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Project], active: 0 }),
            second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
        }),
        floating: vec![],
    };
    frames(&mut h, 3);
    let before_project = h.state().session.project.clone();
    let before_playheads = h.state().session.state.playheads.clone();
    let id = craft_ui::docking::DockArea::<PanelKind>::hit_id(
        filmcraft_ui_egui::dock_area_id(),
        &craft_ui::docking::Hit::Divider(craft_ui::docking::Divider::Split(vec![])),
    );
    h.ctx.memory_mut(|memory| memory.request_focus(id));
    frames(&mut h, 2);
    assert_eq!(h.ctx.memory(|memory| memory.focused()), Some(id));
    snapshots(&mut h, directory.as_deref(), "focused-resize");
    h.event(Event::Key { key: Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    step(&mut h);
    h.event(Event::Key { key: Key::ArrowRight, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    step(&mut h);
    assert_near(first_size(&mut h), 408.0);
    assert_eq!(h.state().session.state.playheads, before_playheads, "the Timeline shortcut must not seek");
    assert!(std::sync::Arc::ptr_eq(&h.state().session.project, &before_project));

    frames(&mut h, 2);
    let element = h.state().auto.find("dock.gutter.").unwrap();
    let from = Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3])).center();
    h.event(Event::PointerMoved(from));
    step(&mut h);
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    step(&mut h);
    for offset in [5.0, 10.0, 15.0, 20.0] {
        h.event(Event::PointerMoved(from + vec2(offset, 0.0)));
        step(&mut h);
    }
    h.event(Event::PointerButton { pos: from + vec2(20.0, 0.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    step(&mut h);
    assert_near(first_size(&mut h), 428.0);
    assert_eq!(h.state().session.state.playheads, before_playheads);
}

fn press(h: &mut Harness<'_, FilmcraftApp>, key: Key) {
    for pressed in [true, false] {
        h.event(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        step(h);
    }
    frames(h, 2);
}

#[test]
fn space_plays_after_a_pane_is_resized_with_the_pointer() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let app = FilmcraftApp::new(session);
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).build_eframe(move |_| app);
    frames(&mut h, 4);
    h.state_mut().ui.focused = PanelKind::Timeline;
    h.state_mut().ui.dock = craft_ui::docking::Layout {
        root: Some(craft_ui::docking::Node::Split {
            axis: craft_ui::layout::SplitAxis::Horizontal,
            size: craft_ui::layout::SplitSize::FixedFirst(400.0),
            first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Project], active: 0 }),
            second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
        }),
        floating: vec![],
    };
    frames(&mut h, 3);
    let element = h.state().auto.find("dock.gutter.").unwrap();
    let from = Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3])).center();
    h.event(Event::PointerMoved(from));
    step(&mut h);
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    step(&mut h);
    for offset in [5.0, 10.0, 15.0, 20.0] {
        h.event(Event::PointerMoved(from + vec2(offset, 0.0)));
        step(&mut h);
    }
    h.event(Event::PointerButton { pos: from + vec2(20.0, 0.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    frames(&mut h, 3);
    assert_near(first_size(&mut h), 420.0);
    // A pointer drag leaves no keyboard focus on the divider, so the editor keeps its shortcuts.
    assert_ne!(
        h.ctx.memory(|memory| memory.focused()),
        Some(craft_ui::docking::DockArea::<PanelKind>::hit_id(
            filmcraft_ui_egui::dock_area_id(),
            &craft_ui::docking::Hit::Divider(craft_ui::docking::Divider::Split(vec![]))
        ))
    );
    press(&mut h, Key::Space);
    assert!(h.state().playback.playing, "Space must start playback after resizing a pane (#1482)");
    press(&mut h, Key::Space);
    assert!(!h.state().playback.playing);
}

/// Space plays while any edge of a floating window's resize grip has keyboard focus, as it does
/// for the bottom-right corner and pane dividers (#1482).
#[test]
fn space_plays_while_any_floating_resize_edge_has_focus() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let app = FilmcraftApp::new(session);
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).build_eframe(move |_| app);
    frames(&mut h, 4);
    let ctx = h.ctx.clone();
    filmcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [300, 200, 400, 300]})).unwrap();
    frames(&mut h, 3);
    use craft_ui::docking::{DockArea, Hit, ResizeEdge};
    for edge in [ResizeEdge::Top, ResizeEdge::Left, ResizeEdge::BottomRight] {
        let grip = DockArea::<PanelKind>::hit_id(filmcraft_ui_egui::dock_area_id(), &Hit::Resize(PanelKind::Info, edge));
        h.ctx.memory_mut(|memory| memory.request_focus(grip));
        frames(&mut h, 2);
        assert_eq!(h.ctx.memory(|memory| memory.focused()), Some(grip), "{edge:?}");
        press(&mut h, Key::Space);
        assert!(h.state().playback.playing, "Space must play with the {edge:?} grip focused");
        press(&mut h, Key::Space);
        assert!(!h.state().playback.playing);
    }
}

/// The divider between groups split in a floating window has an automation id, and Space plays
/// while it has keyboard focus (#1482).
#[test]
fn space_plays_while_a_floating_group_divider_has_focus() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let app = FilmcraftApp::new(session);
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).build_eframe(move |_| app);
    frames(&mut h, 4);
    let ctx = h.ctx.clone();
    filmcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [300, 200, 400, 400]})).unwrap();
    filmcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.dockPanel", json!({"panel": "Project", "anchor": "Info", "zone": "bottom"})).unwrap();
    frames(&mut h, 3);
    use craft_ui::docking::{Divider, DockArea, Hit};
    let area = filmcraft_ui_egui::dock_area_id();
    let hit = Hit::Divider(Divider::WindowSplit(PanelKind::Info, vec![]));
    assert!(DockArea::<PanelKind>::hit_rects(&h.ctx, area).iter().any(|(drawn, _)| *drawn == hit), "no window divider drawn");
    let divider = DockArea::<PanelKind>::hit_id(area, &hit);
    let element = h.state().auto.find("panel.float.0.gutter.").expect("the window divider has no automation id");
    assert_eq!(element.widget_id, Some(format!("{:016x}", divider.value())));
    h.ctx.memory_mut(|memory| memory.request_focus(divider));
    frames(&mut h, 2);
    assert_eq!(h.ctx.memory(|memory| memory.focused()), Some(divider));
    press(&mut h, Key::Space);
    assert!(h.state().playback.playing, "Space must play with the group divider focused");
    press(&mut h, Key::Space);
    assert!(!h.state().playback.playing);
}

/// Tools is an ordinary group: the divider beside it widens and narrows it.
#[test]
fn the_divider_beside_tools_moves_both_ways() {
    let app = FilmcraftApp::new(Session::default());
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).build_eframe(move |_| app);
    frames(&mut h, 4);
    h.state_mut().ui.dock = craft_ui::docking::Layout {
        root: Some(craft_ui::docking::Node::Split {
            axis: craft_ui::layout::SplitAxis::Horizontal,
            size: craft_ui::layout::SplitSize::Ratio(0.06),
            first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Tools], active: 0 }),
            second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
        }),
        floating: vec![],
    };
    frames(&mut h, 3);
    let width = |h: &Harness<'_, FilmcraftApp>| h.state().auto.find("panel.Tools").unwrap().rect[2];
    let before = width(&h);
    let drag = |h: &mut Harness<'_, FilmcraftApp>, dx: f32| {
        let element = h.state().auto.find("dock.gutter.").unwrap();
        let from = Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3])).center();
        h.event(Event::PointerMoved(from));
        step(h);
        h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        step(h);
        for step_index in 1..=4 {
            h.event(Event::PointerMoved(from + vec2(dx * step_index as f32 / 4.0, 0.0)));
            step(h);
        }
        h.event(Event::PointerButton { pos: from + vec2(dx, 0.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        frames(h, 3);
    };
    drag(&mut h, 200.0);
    let wider = width(&h);
    assert!(wider >= before + 150.0, "Tools widened only from {before} to {wider}");
    drag(&mut h, -150.0);
    let narrower = width(&h);
    assert!(narrower <= wider - 100.0, "Tools narrowed only from {wider} to {narrower}");
}

/// #4586: dragging the divider beside Tools narrows the Project panel, and its footer controls
/// (view buttons, Zoom slider, Sort Icons, the buttons on the right) must then never be drawn
/// over one another or outside the panel: the ones without room are left out.
#[test]
fn a_project_panel_narrowed_beside_tools_keeps_its_footer_controls_apart() {
    for view in ["icon", "list"] {
        for (gutter, dx) in
            [("dock.gutter.b", -60.0), ("dock.gutter.b", -120.0), ("dock.gutter.b", -200.0), ("dock.gutter.bb", -200.0), ("dock.gutter.b", -330.0)]
        {
            let mut session = Session::default();
            session.execute("file.openDemoProject", json!({})).unwrap();
            session.execute("project.view.set", json!({"view": view})).unwrap();
            let app = FilmcraftApp::new(session);
            let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000).build_eframe(move |_| app);
            frames(&mut h, 4);
            let element = h.state().auto.find(gutter).unwrap();
            let from = Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3])).center();
            drag_with(&mut h, PointerButton::Primary, from, from + vec2(dx, 0.0));
            let rect = |r: [f32; 4]| Rect::from_min_size(pos2(r[0], r[1]), vec2(r[2], r[3]));
            let panel = rect(h.state().auto.find("panel.Project").unwrap().rect);
            assert!(panel.width() < 360.0, "{view} {gutter} {dx}: the Project panel is still {} wide", panel.width());
            let controls: Vec<(String, Rect)> = h
                .state()
                .auto
                .elements
                .iter()
                .filter(|e| ["project.view.", "project.iconSize", "project.sortIcons", "project.button."].iter().any(|p| e.id.starts_with(p)))
                .map(|e| (e.id.clone(), rect(e.rect)))
                .collect();
            assert!(controls.iter().any(|(id, _)| id == "project.view.List"), "{view} {gutter} {dx}: no footer drawn: {controls:?}");
            let width = panel.width();
            for (i, (id, r)) in controls.iter().enumerate() {
                // the view buttons come first and stay put; any other control fits in the panel
                if !id.starts_with("project.view.") {
                    assert!(r.min.x >= panel.min.x && r.max.x <= panel.max.x, "{view} {gutter} {dx}: {id} {r:?} is outside the {width}-wide panel {panel:?}");
                }
                for (other, o) in &controls[i + 1..] {
                    assert!(!r.intersects(*o), "{view} {gutter} {dx}: {id} {r:?} overlaps {other} {o:?} in the {width}-wide panel");
                }
            }
        }
    }
}

/// #4586: when the Project panel becomes too narrow for the Zoom slider while that slider is being
/// dragged, the drag still ends: the size it reached is saved, or Escape keeps the size it started
/// from. Neither is left as an unsaved preview. A bin tab's slider does the same (#4820 review).
#[test]
fn a_zoom_drag_ends_when_the_panel_gets_too_narrow_for_the_slider() {
    for (bin_tab, button) in [(false, PointerButton::Primary), (true, PointerButton::Primary), (true, PointerButton::Secondary)] {
        for escape in [false, true] {
            let mut session = Session::default();
            session.execute("file.openDemoProject", json!({})).unwrap();
            session.execute("project.view.set", json!({"view": "icon"})).unwrap();
            let mut app = FilmcraftApp::new(session);
            if bin_tab {
                let bin = app.session.project.root.id.0;
                app.ui.project_panel.tabs.push(BinTab { bin, view: ViewMode::Icon, icon_size: 110.0, ..Default::default() });
                app.ui.project_panel.active_tab = Some(0);
            }
            let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000).build_eframe(move |_| app);
            frames(&mut h, 4);
            let pre = if bin_tab { "projectBin.0" } else { "project" };
            let size = |h: &Harness<'_, FilmcraftApp>| match bin_tab {
                false => h.state().session.prefs.project_panel.view.icon_size,
                true => h.state().ui.project_panel.tabs[0].icon_size,
            };
            let start = size(&h);
            let slider = format!("{pre}.iconSize");
            let r = h.state().auto.find(&slider).expect("the Zoom slider").rect;
            let from = pos2(r[0] + r[2] * 0.3, r[1] + r[3] * 0.5);
            let to = pos2(r[0] + r[2] * 0.9, r[1] + r[3] * 0.5);
            h.event(Event::PointerMoved(from));
            step(&mut h);
            h.event(Event::PointerButton { pos: from, button, pressed: true, modifiers: Modifiers::NONE });
            step(&mut h);
            for fraction in [0.1, 0.3, 0.5, 0.7, 0.9, 1.0] {
                h.event(Event::PointerMoved(from.lerp(to, fraction)));
                step(&mut h);
            }
            // the panel's slider previews its size in UI state; a bin tab's writes the size at once
            let dragged = if bin_tab { size(&h) } else { h.state().ui.project_panel.icon_size_drag.expect("the Zoom drag did not start") };
            assert_ne!(dragged, start, "bin tab {bin_tab}: the drag did not change the thumbnail size");
            // the panel narrows under the pointer, so the footer has no room for the slider
            h.state_mut().ui.dock = craft_ui::docking::Layout {
                root: Some(craft_ui::docking::Node::Split {
                    axis: craft_ui::layout::SplitAxis::Horizontal,
                    size: craft_ui::layout::SplitSize::FixedFirst(160.0),
                    first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Project], active: 0 }),
                    second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
                }),
                floating: vec![],
            };
            frames(&mut h, 3);
            let width = h.state().auto.find("panel.Project").expect("the Project panel").rect[2];
            assert!(h.state().auto.find(&slider).is_none(), "bin tab {bin_tab} {button:?}: the {width}-wide footer still draws the Zoom slider");
            if escape {
                press(&mut h, Key::Escape);
            }
            h.event(Event::PointerButton { pos: to, button, pressed: false, modifiers: Modifiers::NONE });
            frames(&mut h, 3);
            if !bin_tab {
                assert!(h.state().ui.project_panel.icon_size_drag.is_none(), "escape {escape}: the drag is still previewed");
            }
            let expected = if escape { start } else { dragged };
            assert!((size(&h) - expected).abs() < 0.5, "bin tab {bin_tab} {button:?} escape {escape}: the size is {} not {expected}", size(&h));
        }
    }
}

/// #4586: the size a bin tab's Zoom drag started from is not put back by a later Escape when that
/// drag ended while the tab's footer was not drawn.
#[test]
fn a_leftover_zoom_start_size_is_not_restored_by_a_later_escape() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    session.execute("project.view.set", json!({"view": "icon"})).unwrap();
    let mut app = FilmcraftApp::new(session);
    let bin = app.session.project.root.id.0;
    app.ui.project_panel.tabs.push(BinTab { bin, view: ViewMode::Icon, icon_size: 110.0, ..Default::default() });
    app.ui.project_panel.active_tab = Some(0);
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000).build_eframe(move |_| app);
    frames(&mut h, 4);
    let size = |h: &Harness<'_, FilmcraftApp>| h.state().ui.project_panel.tabs[0].icon_size;
    let r = h.state().auto.find("projectBin.0.iconSize").expect("the Zoom slider").rect;
    let from = pos2(r[0] + r[2] * 0.3, r[1] + r[3] * 0.5);
    let to = pos2(r[0] + r[2] * 0.9, r[1] + r[3] * 0.5);
    h.event(Event::PointerMoved(from));
    step(&mut h);
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    step(&mut h);
    for fraction in [0.1, 0.3, 0.5, 0.7, 0.9, 1.0] {
        h.event(Event::PointerMoved(from.lerp(to, fraction)));
        step(&mut h);
    }
    let dragged = size(&h);
    assert_ne!(dragged, 110.0, "the drag did not change the thumbnail size");
    // the tab is switched away from during the drag, and the button is released there
    h.state_mut().ui.project_panel.active_tab = None;
    frames(&mut h, 3);
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    frames(&mut h, 3);
    // a button held since before the panel narrows, then Escape
    let blank = pos2(700.0, 450.0);
    h.event(Event::PointerMoved(blank));
    step(&mut h);
    h.event(Event::PointerButton { pos: blank, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    step(&mut h);
    h.state_mut().ui.project_panel.active_tab = Some(0);
    h.state_mut().ui.dock = craft_ui::docking::Layout {
        root: Some(craft_ui::docking::Node::Split {
            axis: craft_ui::layout::SplitAxis::Horizontal,
            size: craft_ui::layout::SplitSize::FixedFirst(160.0),
            first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Project], active: 0 }),
            second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
        }),
        floating: vec![],
    };
    frames(&mut h, 3);
    assert!(h.state().auto.find("projectBin.0.iconSize").is_none(), "the footer still draws the Zoom slider");
    press(&mut h, Key::Escape);
    frames(&mut h, 2);
    assert!((size(&h) - dragged).abs() < 0.5, "Escape put the tab's size back to {} from {dragged}", size(&h));
}

/// #4586: a hidden Zoom drag ends at the first button release, as the slider's own does, even
/// while another button is still held: a later Escape does not put the starting size back.
#[test]
fn a_hidden_zoom_drag_ends_at_the_first_release_while_another_button_is_held() {
    for bin_tab in [false, true] {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("project.view.set", json!({"view": "icon"})).unwrap();
        let mut app = FilmcraftApp::new(session);
        if bin_tab {
            let bin = app.session.project.root.id.0;
            app.ui.project_panel.tabs.push(BinTab { bin, view: ViewMode::Icon, icon_size: 110.0, ..Default::default() });
            app.ui.project_panel.active_tab = Some(0);
        }
        let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000).build_eframe(move |_| app);
        frames(&mut h, 4);
        let pre = if bin_tab { "projectBin.0" } else { "project" };
        let size = |h: &Harness<'_, FilmcraftApp>| match bin_tab {
            false => h.state().session.prefs.project_panel.view.icon_size,
            true => h.state().ui.project_panel.tabs[0].icon_size,
        };
        let start = size(&h);
        let slider = format!("{pre}.iconSize");
        let r = h.state().auto.find(&slider).expect("the Zoom slider").rect;
        let from = pos2(r[0] + r[2] * 0.3, r[1] + r[3] * 0.5);
        let to = pos2(r[0] + r[2] * 0.9, r[1] + r[3] * 0.5);
        h.event(Event::PointerMoved(from));
        step(&mut h);
        h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        step(&mut h);
        for fraction in [0.1, 0.3, 0.5, 0.7, 0.9, 1.0] {
            h.event(Event::PointerMoved(from.lerp(to, fraction)));
            step(&mut h);
        }
        let dragged = if bin_tab { size(&h) } else { h.state().ui.project_panel.icon_size_drag.expect("the Zoom drag did not start") };
        assert_ne!(dragged, start, "bin tab {bin_tab}: the drag did not change the thumbnail size");
        // the panel narrows under the pointer, so the footer has no room for the slider
        h.state_mut().ui.dock = craft_ui::docking::Layout {
            root: Some(craft_ui::docking::Node::Split {
                axis: craft_ui::layout::SplitAxis::Horizontal,
                size: craft_ui::layout::SplitSize::FixedFirst(160.0),
                first: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Project], active: 0 }),
                second: Box::new(craft_ui::docking::Node::Tabs { panels: vec![PanelKind::Timeline], active: 0 }),
            }),
            floating: vec![],
        };
        frames(&mut h, 3);
        assert!(h.state().auto.find(&slider).is_none(), "bin tab {bin_tab}: the footer still draws the Zoom slider");
        // a second button goes down, then the one that began the drag is released
        h.event(Event::PointerButton { pos: to, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE });
        step(&mut h);
        h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        frames(&mut h, 3);
        press(&mut h, Key::Escape);
        h.event(Event::PointerButton { pos: to, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE });
        frames(&mut h, 3);
        if !bin_tab {
            assert!(h.state().ui.project_panel.icon_size_drag.is_none(), "the drag is still previewed");
        }
        assert!((size(&h) - dragged).abs() < 0.5, "bin tab {bin_tab}: Escape after the release made the size {} not {dragged}", size(&h));
    }
}

fn drag_with(h: &mut Harness<'_, FilmcraftApp>, button: PointerButton, from: egui::Pos2, to: egui::Pos2) {
    h.event(Event::PointerMoved(from));
    step(h);
    h.event(Event::PointerButton { pos: from, button, pressed: true, modifiers: Modifiers::NONE });
    step(h);
    for fraction in [0.05, 0.25, 0.5, 0.75, 1.0] {
        h.event(Event::PointerMoved(from.lerp(to, fraction)));
        step(h);
    }
    h.event(Event::PointerButton { pos: to, button, pressed: false, modifiers: Modifiers::NONE });
    frames(h, 4);
}

/// Only the primary button moves a panel or resizes a floating one: a right-button drag on a
/// panel's grip or on a floating panel's corner changes nothing, a left-button one does.
#[test]
fn only_a_left_button_drag_moves_or_resizes_a_panel() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let app = FilmcraftApp::new(session);
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(10_000).build_eframe(move |_| app);
    frames(&mut h, 4);
    let center = |h: &Harness<'_, FilmcraftApp>, id: &str| {
        let r = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is missing")).rect;
        pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    };
    let before = h.state().ui.dock.clone();
    let (grip, target) = (center(&h, "panel.drag.Tools"), center(&h, "panel.Program"));
    drag_with(&mut h, PointerButton::Secondary, grip, target);
    assert_eq!(h.state().ui.dock, before, "a right-button drag on a grip moved the panel");
    drag_with(&mut h, PointerButton::Primary, grip, target);
    assert_ne!(h.state().ui.dock, before, "a left-button drag on a grip did not move the panel");

    let ctx = h.ctx.clone();
    filmcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    frames(&mut h, 4);
    let floated = h.state().ui.dock.floating[0].rect;
    let corner = center(&h, "panel.float.0.resize");
    drag_with(&mut h, PointerButton::Secondary, corner, corner + vec2(36.0, 24.0));
    assert_eq!(h.state().ui.dock.floating[0].rect, floated, "a right-button drag on the corner resized the window");
    drag_with(&mut h, PointerButton::Primary, corner, corner + vec2(36.0, 24.0));
    assert_ne!(h.state().ui.dock.floating[0].rect, floated, "a left-button drag on the corner left the window as it was");
}
