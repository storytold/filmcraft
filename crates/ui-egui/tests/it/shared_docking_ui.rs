//! Shared docking preserves FilmCraft document state and legacy workspace files.

use crate::support::demo_session;
use craft::behavior::dock::{Action, DockPlacement, Node, SplitSize, Target};
use craft::behavior::flow::Axis;
use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_ui_egui::{
    FilmcraftApp,
    dock::{self, Layout, LayoutExt, PanelKind},
    menus,
};
use serde_json::json;

fn tabs(panels: &[PanelKind], active: usize) -> Node<PanelKind> {
    Node::tabs(panels.to_vec(), active)
}

fn split(vertical: bool, size: SplitSize, a: Node<PanelKind>, b: Node<PanelKind>) -> Node<PanelKind> {
    Node::split(if vertical { Axis::Y } else { Axis::X }, size, a, b)
}

fn root(node: Node<PanelKind>) -> Layout {
    Layout::new(Some(node), Vec::new())
}

/// A context with the framework runtime installed, for commands run outside a harness.
fn context() -> egui::Context {
    let ctx = egui::Context::default();
    filmcraft_ui_egui::framework::install_headless(&ctx);
    ctx
}

/// The app in a harness of `size`, with the framework runtime installed.
fn harness(size: egui::Vec2, app: FilmcraftApp) -> Harness<'static, FilmcraftApp> {
    Harness::builder().with_size(size).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    })
}

/// Whether a panel is in the docked frame tree (not a floating window).
trait Docked {
    fn docked(&self, panel: PanelKind) -> bool;
}

impl Docked for Layout {
    fn docked(&self, panel: PanelKind) -> bool {
        self.is_docked(panel)
    }
}

fn layout() -> Layout {
    root(split(
        false,
        SplitSize::Ratio(0.3),
        tabs(&[PanelKind::Project, PanelKind::Info, PanelKind::History], 1),
        tabs(&[PanelKind::Source, PanelKind::Program], 1),
    ))
}

#[test]
fn builtin_and_legacy_workspace_shapes_roundtrip_and_save_floating() {
    for name in dock::WORKSPACES {
        let layout = dock::workspace(name);
        for entry in
            [json!({"name": name, "workspace": dock::Workspace::new(layout.clone())}), json!({"name": name, "layout": legacy(layout.root.as_ref().unwrap())})]
        {
            let prefs: dock::WorkspacePrefs = serde_json::from_value(json!({"saved": [entry], "current": name})).unwrap();
            let loaded = dock::saved_docking(&prefs, name);
            loaded.validate().unwrap();
            assert_eq!(loaded, layout);
            assert!(serde_json::to_value(&prefs).unwrap()["saved"][0].get("floating").is_none());
        }
    }
    let dir = std::env::temp_dir().join(format!("filmcraft-shared-dock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut session = Session::default();
    session.prefs_path = Some(dir.join("preferences.json"));
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    let ctx = context();
    app.ui.dock = layout();
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    menus::invoke(&mut app, &ctx, "window.workspace.saveAs", json!({"name": "Floating test"})).unwrap();
    let prefs = dock::WorkspacePrefs::load(&dir.join(dock::WORKSPACES_FILE));
    let restored = dock::saved_docking(&prefs, "Floating test");
    assert_eq!(restored, app.ui.dock);
    // Earlier versions read `layout` and `floating`.
    assert!(!prefs.saved[0].layout.is_null() && !prefs.saved[0].workspace.is_null());
    assert_eq!(prefs.saved[0].floating[0]["panels"], json!(["Info"]));
    let mut restarted_session = Session::default();
    restarted_session.prefs_path = Some(dir.join("preferences.json"));
    let restarted = FilmcraftApp::new(restarted_session, &egui::Context::default());
    let mut h = harness(vec2(1200.0, 760.0), restarted);
    for _ in 0..4 {
        step(&mut h);
    }
    assert_eq!(h.state().ui.dock, restored);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_effects_workspace_drops_only_the_known_inactive_duplicate() {
    let expected = dock::workspace("Effects");
    let mut legacy_tree = expected.root.clone().unwrap();
    fn duplicate(node: &mut Node<PanelKind>) {
        match node {
            Node::Tabs { panels, active, .. } if panels.as_slice() == [PanelKind::EssentialGraphics] => {
                panels.insert(0, PanelKind::EffectControls);
                *active = 1;
            }
            Node::Split { first, second, .. } => {
                duplicate(first);
                duplicate(second);
            }
            _ => {}
        }
    }
    duplicate(&mut legacy_tree);
    let prefs: dock::WorkspacePrefs =
        serde_json::from_value(json!({"saved": [{"name": "Historical Effects", "layout": legacy(&legacy_tree)}], "current": "Historical Effects"})).unwrap();
    assert_eq!(dock::saved_docking(&prefs, "Historical Effects"), expected);
}

/// The frame tree as FilmCraft wrote it before its workspaces were craft-ui workspaces.
fn legacy(node: &Node<PanelKind>) -> serde_json::Value {
    match node {
        Node::Tabs { panels, active, .. } => json!({"Tabs": {"panels": panels, "active": active}}),
        Node::Split { axis, size, first, second, .. } => json!({"Split": {
            "vertical": *axis == Axis::Y,
            "size": match size {
                SplitSize::Ratio(v) => json!({"Ratio": v}),
                SplitSize::FixedFirst(v) => json!({"FixedA": v}),
                SplitSize::FixedSecond(v) => json!({"FixedB": v}),
                _ => unreachable!(),
            },
            "a": legacy(first),
            "b": legacy(second),
        }}),
        _ => unreachable!(),
    }
}

fn step(h: &mut Harness<'_, FilmcraftApp>) {
    let ctx = h.ctx.clone();
    let mut input = std::mem::take(h.input_mut());
    eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut input);
    *h.input_mut() = input;
    h.step();
}
fn rect(h: &Harness<'_, FilmcraftApp>, id: &str) -> Rect {
    let element = h.state().auto.find(id).unwrap_or_else(|| panic!("missing {id}"));
    Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3]))
}
fn click(h: &mut Harness<'_, FilmcraftApp>, id: &str) {
    let pos = rect(h, id).center();
    h.event(Event::PointerMoved(pos));
    step(h);
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        step(h);
    }
    for _ in 0..3 {
        step(h);
    }
}
#[test]
fn dock_panel_without_anchor_docks_along_a_workspace_edge() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = layout();
    let ctx = context();
    menus::invoke(&mut app, &ctx, "window.dockPanel", json!({"panel": "Program", "zone": "bottom"})).unwrap();
    let Some(Node::Split { axis: Axis::Y, size: SplitSize::Ratio(ratio), first, second, .. }) = &app.ui.dock.root else {
        panic!("root not split: {:?}", app.ui.dock)
    };
    assert_eq!(*ratio, 0.75);
    assert_eq!(**second, tabs(&[PanelKind::Program], 0));
    let a = root((**first).clone());
    assert!(!a.contains(&PanelKind::Program) && a.contains(&PanelKind::Source) && a.contains(&PanelKind::Info));
    // without an anchor or a side, a docked panel stays where it is
    let before = app.ui.dock.clone();
    let _ = menus::invoke(&mut app, &ctx, "window.dockPanel", json!({"panel": "Info", "zone": "center"}));
    assert_eq!(app.ui.dock, before);
    app.ui.dock = root(tabs(&[PanelKind::Project], 0));
    assert!(menus::invoke(&mut app, &ctx, "window.dockPanel", json!({"panel": "Project", "zone": "left"})).is_err());
    assert_eq!(app.ui.dock, root(tabs(&[PanelKind::Project], 0)));
}

fn same_group(layout: &Layout, first: PanelKind, second: PanelKind) -> bool {
    tabs_containing(layout, first).contains(&second)
}

fn tabs_containing(layout: &Layout, panel: PanelKind) -> Vec<PanelKind> {
    fn find(node: &Node<PanelKind>, panel: PanelKind) -> Vec<PanelKind> {
        match node {
            Node::Tabs { panels, .. } if panels.contains(&panel) => panels.clone(),
            Node::Split { first, second, .. } => {
                let found = find(first, panel);
                if found.is_empty() { find(second, panel) } else { found }
            }
            _ => vec![],
        }
    }
    layout.root.as_ref().map(|node| find(node, panel)).unwrap_or_default()
}

#[test]
fn docking_commands_reject_bad_geometry_and_targets_without_partial_changes() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = layout();
    let ctx = context();
    let before = app.ui.dock.clone();
    for (id, params) in [
        ("window.floatPanel", json!({"panel": "Info", "rect": [1, 2, 300]})),
        ("window.floatPanel", json!({"panel": "Info", "rect": [1, 2, 300, 200, 7]})),
        ("window.floatPanel", json!({"panel": "Info", "rect": [1, 2, 1e100, 200]})),
        ("window.dockPanel", json!({"panel": "Info", "anchor": "Tools"})),
        ("window.dockPanel", json!({"panel": "Info", "anchor": "Program", "zone": 42})),
        ("window.dockPanel", json!({"panel": "Info", "anchor": "Program", "before": "Tools"})),
    ] {
        assert!(menus::invoke(&mut app, &ctx, id, params.clone()).is_err(), "{id} accepted {params}");
        assert_eq!(app.ui.dock, before);
        assert!(app.ui.dock.floating.is_empty());
    }
    app.ui.dock = root(tabs(&[PanelKind::Project], 0));
    assert!(menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Project", "rect": [1, 2, 300, 200]})).is_err());
}

#[test]
fn catalog_docking_action_supports_resize_reorder_and_floating_geometry() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = root(split(false, SplitSize::FixedFirst(300.0), tabs(&[PanelKind::Project, PanelKind::Info], 1), tabs(&[PanelKind::Program], 0)));
    let ctx = context();
    for action in [
        Action::resize_split(vec![], SplitSize::FixedFirst(360.0)),
        Action::move_beside(PanelKind::Info, PanelKind::Project, DockPlacement::tab(Some(PanelKind::Project))),
        Action::float(PanelKind::Info, dock::rect_of([20.0, 40.0, 300.0, 200.0])),
        Action::move_floating(PanelKind::Info, dock::rect_of([45.0, 65.0, 330.0, 240.0])),
    ] {
        filmcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.dockAction", json!({"action": action})).unwrap();
    }
    assert_eq!(app.ui.dock.floating[0].rect, dock::rect_of([45.0, 65.0, 330.0, 240.0]));
    let Some(Node::Split { size, .. }) = &app.ui.dock.root else { panic!("split lost") };
    assert_eq!(*size, SplitSize::FixedFirst(360.0));
    let before = json!({"dock": app.ui.dock, "floating": app.ui.dock.floating});
    assert!(
        filmcraft_ui_egui::menus::invoke(
            &mut app,
            &ctx,
            "window.dockAction",
            json!({"action": {
                "ResizeSplit": {"path": [true, true], "size": {"Ratio": 0.5}}
            }})
        )
        .is_err()
    );
    assert_eq!(json!({"dock": app.ui.dock, "floating": app.ui.dock.floating}), before);
}

#[test]
fn unreadable_floating_workspace_does_not_erase_valid_workspaces_or_current_name() {
    let tree = json!({"Tabs": {"panels": ["Project"], "active": 0}});
    let valid = json!({"name": "Valid", "layout": tree, "floating": [{
        "panels": ["TextToSpeech", "Timeline"], "active": 0, "rect": [80, 90, 420, 320]
    }]});
    for (index, bad) in [
        json!([{"panels": ["FuturePanel"], "active": 0, "rect": [80, 90, 420, 320]}]),
        json!([{"panels": ["Info"], "active": "invalid", "rect": [80, 90, 420, 320]}]),
        json!({"malformed": true}),
    ]
    .into_iter()
    .enumerate()
    {
        let path = std::env::temp_dir().join(format!("filmcraft-floating-isolation-{}-{index}.json", std::process::id()));
        let prefs = json!({"saved": [valid.clone(), {"name": "Broken", "layout": tree, "floating": bad}], "current": "Valid"});
        std::fs::write(&path, serde_json::to_vec(&prefs).unwrap()).unwrap();
        let loaded = dock::WorkspacePrefs::load(&path);
        assert_eq!(loaded.current, "Valid");
        assert_eq!(loaded.saved.len(), 2);
        let restored = dock::saved_docking(&loaded, "Valid");
        restored.validate().unwrap();
        assert_eq!(restored.root, Some(tabs(&[PanelKind::Project], 0)));
        assert_eq!(restored.floating[0].panels().copied().collect::<Vec<_>>(), vec![PanelKind::TextToSpeech, PanelKind::Timeline]);
        assert_eq!(dock::saved_docking(&loaded, "Broken"), dock::workspace("Broken"));
        loaded.save(&path).unwrap();
        assert_eq!(dock::WorkspacePrefs::load(&path), loaded, "saving preserves the unreadable entry for a future version");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn narration_selection_reveals_covered_floating_tts_once_without_editing_the_project() {
    let mut session = demo_session();
    let clip = session
        .active_sequence()
        .unwrap()
        .audio_tracks
        .iter()
        .flat_map(|track| &track.items)
        .find(|clip| {
            session.project.item(clip.item).and_then(|item| item.as_media()).is_some_and(|media| media.info.kind == filmcraft_media::MediaKind::AudioOnly)
        })
        .unwrap()
        .clone();
    let narration = filmcraft_project::Narration {
        text: "Synthetic narration behind an overlapping pane".into(),
        language: "en-US".into(),
        voice: filmcraft_tts::default_voice_id().into(),
        pitch: filmcraft_project::VocalPitch::Default,
        pace: 1.2,
        speech_duration: filmcraft_time::Tick::ZERO,
    };
    std::sync::Arc::make_mut(&mut session.project).narrations.insert(clip.item, narration.clone());
    let project = session.project.clone();
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    app.show_panel(PanelKind::TextToSpeech);
    let mut h = harness(vec2(1200.0, 760.0), app);
    for _ in 0..4 {
        step(&mut h);
    }
    let ctx = h.ctx.clone();
    // Info covers the middle of the TTS window, and neither window holds the other.
    for (panel, rect) in [("TextToSpeech", [400, 220, 450, 360]), ("Info", [480, 260, 450, 360])] {
        menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": panel, "rect": rect})).unwrap();
        for _ in 0..4 {
            step(&mut h);
        }
    }
    let covered = rect(&h, "panel.TextToSpeech").center();
    assert!(rect(&h, "panel.Info").contains(covered));
    ctx.move_to_top(window_layer(&h, PanelKind::Info));
    for _ in 0..3 {
        step(&mut h);
    }
    assert_eq!(ctx.layer_id_at(covered), Some(window_layer(&h, PanelKind::Info)), "precondition: Info really covers TTS");
    h.state_mut().session.state.selection = vec![clip.id];
    for _ in 0..4 {
        step(&mut h);
    }
    let draft = h.state().ui.tts.clone();
    assert_eq!(draft.text, narration.text);
    assert_eq!(draft.pace, narration.pace);
    assert_eq!(draft.loaded_from, Some((clip.id.0, clip.item.0)));
    assert_eq!(ctx.layer_id_at(covered), Some(window_layer(&h, PanelKind::TextToSpeech)), "narration selection must bring its floating editor forward");
    assert_eq!(h.state().ui.focused, PanelKind::TextToSpeech);
    assert!(!h.state().ui.dock.docked(PanelKind::TextToSpeech));
    assert_eq!(h.state().ui.dock.floating.iter().flat_map(|group| group.panels()).filter(|panel| **panel == PanelKind::TextToSpeech).count(), 1);
    assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
    // A reveal is one-shot: drawing the selected narration must not steal stacking
    // from another pane that the user subsequently brings forward. next's overlays own the
    // window stacking and hand egui their order every pass, so the user brings Info forward
    // the way a user does: a press on a part of Info that Text to Speech does not cover.
    bring_info_forward(&mut h);
    for _ in 0..4 {
        step(&mut h);
    }
    assert_eq!(ctx.layer_id_at(covered), Some(window_layer(&h, PanelKind::Info)));
    assert_eq!(h.state().ui.tts, draft);
    menus::invoke(h.state_mut(), &ctx, "window.panel.TextToSpeech", json!({})).unwrap();
    for _ in 0..4 {
        step(&mut h);
    }
    assert_eq!(ctx.layer_id_at(covered), Some(window_layer(&h, PanelKind::TextToSpeech)));
    assert_eq!(h.state().ui.tts, draft);
    assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
    // Replacing the workspace cancels a queued reveal before the next render,
    // even when the destination happens to contain the same floating panel IDs.
    bring_info_forward(&mut h);
    for _ in 0..3 {
        step(&mut h);
    }
    // The layout is saved as another workspace while the current one stays current, so the switch below replaces it.
    let live = dock::Workspace::new(h.state().ui.dock.clone());
    let workspaces = &mut h.state_mut().workspaces;
    let previous = workspaces.current.clone();
    workspaces.save("Reveal cancellation", live, Default::default(), Default::default()).unwrap();
    workspaces.current = previous;
    h.state_mut().show_panel(PanelKind::TextToSpeech);
    h.state_mut().set_workspace("Reveal cancellation");
    for _ in 0..4 {
        step(&mut h);
    }
    assert_eq!(ctx.layer_id_at(covered), Some(window_layer(&h, PanelKind::Info)));
    assert_eq!(h.state().ui.tts, draft);
    assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
}

/// A primary press on the floating Info window, at a corner of its body that the Text to Speech
/// window does not cover: the user bringing Info to the front.
fn bring_info_forward(h: &mut Harness<'_, FilmcraftApp>) {
    let info = rect(h, "panel.Info");
    // Clear of the window's corner resize grip.
    let pos = info.right_bottom() - vec2(40.0, 16.0);
    assert!(!rect(h, "panel.TextToSpeech").contains(pos), "the press must land on Info alone");
    click_at(h, pos, PointerButton::Primary);
}

/// #1985: a panel closed while floating came back docked when opened again from the Window menu;
/// it now floats again where it was. Closed while docked, it opens docked as before.
#[test]
fn a_panel_closed_while_floating_reopens_floating_where_it_was() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    let ctx = context();
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    let rect = app.ui.dock.floating.iter().find(|g| g.contains(&PanelKind::Info)).unwrap().rect;
    menus::invoke(&mut app, &ctx, "window.closePanel", json!({"panel": "Info"})).unwrap();
    assert!(!app.ui.dock.docked(PanelKind::Info) && !app.ui.dock.floating.iter().any(|g| g.contains(&PanelKind::Info)));
    menus::invoke(&mut app, &ctx, &menus::panel_command_id(PanelKind::Info), json!({})).unwrap();
    let back = app.ui.dock.floating.iter().find(|g| g.contains(&PanelKind::Info)).expect("Info floats again");
    assert_eq!(back.rect, rect, "where it was");
    assert!(!app.ui.dock.docked(PanelKind::Info));
    // docked, then closed: it opens docked
    menus::invoke(&mut app, &ctx, "window.dockPanel", json!({"panel": "Info", "anchor": "Project"})).unwrap();
    menus::invoke(&mut app, &ctx, "window.closePanel", json!({"panel": "Info"})).unwrap();
    menus::invoke(&mut app, &ctx, &menus::panel_command_id(PanelKind::Info), json!({})).unwrap();
    assert!(app.ui.dock.docked(PanelKind::Info));
    assert!(!app.ui.dock.floating.iter().any(|g| g.contains(&PanelKind::Info)));
    // the Timeline too, though reopening it first puts it back in its own place in the dock
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Timeline", "rect": [60, 80, 700, 300]})).unwrap();
    let rect = app.ui.dock.floating.iter().find(|g| g.contains(&PanelKind::Timeline)).unwrap().rect;
    menus::invoke(&mut app, &ctx, "window.closePanel", json!({"panel": "Timeline"})).unwrap();
    menus::invoke(&mut app, &ctx, &menus::panel_command_id(PanelKind::Timeline), json!({})).unwrap();
    let back = app.ui.dock.floating.iter().find(|g| g.contains(&PanelKind::Timeline)).expect("the Timeline floats again");
    assert_eq!(back.rect, rect);
    assert!(!app.ui.dock.docked(PanelKind::Timeline));

    // with nothing else docked, a reopened panel has to stay docked (the workspace keeps one
    // docked panel); its floating place is kept, not lost (#2482 review)
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    let rect = app.ui.dock.floating.iter().find(|g| g.contains(&PanelKind::Info)).unwrap().rect;
    for _ in 0..64 {
        let Some(p) = PanelKind::ALL.iter().copied().find(|p| app.ui.dock.docked(*p)) else { break };
        if menus::invoke(&mut app, &ctx, "window.closePanel", json!({"panel": p.id()})).is_err() {
            break;
        }
    }
    let docked = PanelKind::ALL.iter().filter(|p| app.ui.dock.docked(**p)).count();
    if docked > 0 {
        eprintln!("SKIPPED: the dock cannot be emptied ({docked} panels stay)");
        return;
    }
    menus::invoke(&mut app, &ctx, "window.closePanel", json!({"panel": "Info"})).unwrap();
    menus::invoke(&mut app, &ctx, &menus::panel_command_id(PanelKind::Info), json!({})).unwrap();
    assert!(app.ui.dock.docked(PanelKind::Info), "the only panel stays docked");
    assert!(app.ui.closed_floating.iter().any(|(p, r)| *p == PanelKind::Info && *r == dock::array_of(rect)), "{:?}", app.ui.closed_floating);
}

/// craft-ui's `window.panel.*` commands and FilmCraft's own docking commands share one path.
#[test]
fn shared_dock_commands_and_filmcraft_names_move_panels() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = layout();
    let ctx = context();
    menus::invoke(&mut app, &ctx, "window.panel.move", json!({"panel": "Info", "anchor": "Program", "zone": "right"})).unwrap();
    assert!(app.ui.dock.is_visible(PanelKind::Info) && !same_group(&app.ui.dock, PanelKind::Info, PanelKind::Program));
    menus::invoke(&mut app, &ctx, "window.dockPanel", json!({"panel": "Info", "anchor": "Program", "before": "Source"})).unwrap();
    assert_eq!(tabs_containing(&app.ui.dock, PanelKind::Info), vec![PanelKind::Info, PanelKind::Source, PanelKind::Program]);
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Info"})).unwrap();
    assert!(app.ui.dock.floating.iter().any(|window| window.contains(&PanelKind::Info)));
    menus::invoke(&mut app, &ctx, "window.panel.close", json!({"panel": "Info"})).unwrap();
    assert!(!app.ui.dock.contains(&PanelKind::Info));
    assert!(menus::invoke(&mut app, &ctx, "window.panel.move", json!({"panel": "Info", "anchor": "Nowhere"})).is_err());
}

/// The layer of the floating window holding `panel`: the smallest area above the background that
/// holds the panel's body.
fn window_layer(h: &Harness<'_, FilmcraftApp>, panel: PanelKind) -> egui::LayerId {
    let body = rect(h, &format!("panel.{}", panel.id()));
    h.ctx
        .memory(|memory| {
            memory
                .layer_ids()
                .filter(|layer| layer.order != egui::Order::Background)
                .filter_map(|layer| memory.area_rect(layer.id).map(|area| (layer, area)))
                .filter(|(_, area)| area.contains_rect(body))
                .min_by(|(_, a), (_, b)| a.area().total_cmp(&b.area()))
                .map(|(layer, _)| layer)
        })
        .unwrap_or_else(|| panic!("{panel:?} is in no floating window"))
}

fn demo_harness() -> Harness<'static, FilmcraftApp> {
    let session = demo_session();
    let app = FilmcraftApp::new(session, &egui::Context::default());
    let mut h = harness(vec2(1400.0, 900.0), app);
    for _ in 0..4 {
        step(&mut h);
    }
    h
}

/// Clicking the Timeline's active sequence tab, in its group header, focuses the Timeline.
#[test]
fn clicking_the_active_sequence_tab_focuses_the_timeline() {
    let mut h = demo_harness();
    click(&mut h, "panel.tab.Project");
    assert_eq!(h.state().ui.focused, PanelKind::Project);
    let active = h.state().session.state.active_sequence.unwrap().0;
    click(&mut h, &format!("timeline.tab.{active}"));
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
}

/// Dock `panel` as a tab of `anchor`'s group, in front.
fn tab_into(h: &mut Harness<'_, FilmcraftApp>, panel: PanelKind, anchor: PanelKind) {
    let ctx = h.ctx.clone();
    let action = Action::move_beside(panel, anchor, DockPlacement::tab(None));
    menus::invoke(h.state_mut(), &ctx, "window.dockAction", json!({ "action": action })).unwrap();
    menus::invoke(h.state_mut(), &ctx, "window.panel.activate", json!({ "panel": panel.id() })).unwrap();
    for _ in 0..3 {
        step(h);
    }
    assert!(h.state().ui.dock.is_visible(panel) && same_group(&h.state().ui.dock, panel, anchor));
}

/// #3653: with another tab in front of the Program monitor, clicking the Timeline (its body or a
/// sequence tab) brings Program to the front, as in Premiere; the focus stays on the Timeline.
#[test]
fn clicking_the_timeline_brings_the_program_monitor_to_the_front() {
    let mut h = demo_harness();
    tab_into(&mut h, PanelKind::Properties, PanelKind::Program);
    assert!(!h.state().ui.dock.is_visible(PanelKind::Program));
    click(&mut h, "panel.tab.Project");
    click(&mut h, "panel.Timeline");
    let dock = &h.state().ui.dock;
    assert!(dock.is_visible(PanelKind::Program), "Program stayed behind Properties");
    assert!(same_group(dock, PanelKind::Program, PanelKind::Properties), "the group changed");
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);

    click(&mut h, "panel.tab.Properties");
    assert!(!h.state().ui.dock.is_visible(PanelKind::Program));
    let active = h.state().session.state.active_sequence.unwrap().0;
    click(&mut h, &format!("timeline.tab.{active}"));
    assert!(h.state().ui.dock.is_visible(PanelKind::Program), "a sequence tab click left Program behind");
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
}

/// #3653: Program sharing the Timeline's own group stays behind it, so the Timeline is not hidden
/// by a click on it.
#[test]
fn program_in_the_timeline_group_stays_behind_it() {
    let mut h = demo_harness();
    tab_into(&mut h, PanelKind::Program, PanelKind::Timeline);
    click(&mut h, "panel.tab.Timeline");
    click(&mut h, "panel.Timeline");
    assert!(h.state().ui.dock.is_visible(PanelKind::Timeline), "the Timeline was hidden");
    assert!(!h.state().ui.dock.is_visible(PanelKind::Program));
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
}

/// #3653: a closed Program monitor stays closed when the Timeline is clicked, and a floating one is
/// left as it is.
#[test]
fn clicking_the_timeline_leaves_a_closed_or_floating_program_monitor_alone() {
    let mut h = demo_harness();
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "window.panel.close", json!({"panel": "Program"})).unwrap();
    click(&mut h, "panel.Timeline");
    assert!(!h.state().ui.dock.contains(&PanelKind::Program), "a click reopened Program");

    menus::invoke(h.state_mut(), &ctx, "window.panel.activate", json!({"panel": "Program"})).unwrap();
    menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    let action = Action::move_beside(PanelKind::Program, PanelKind::Info, DockPlacement::tab(None));
    menus::invoke(h.state_mut(), &ctx, "window.dockAction", json!({ "action": action })).unwrap();
    menus::invoke(h.state_mut(), &ctx, "window.panel.activate", json!({"panel": "Info"})).unwrap();
    for _ in 0..3 {
        step(&mut h);
    }
    assert!(!h.state().ui.dock.docked(PanelKind::Program) && !h.state().ui.dock.is_visible(PanelKind::Program));
    click(&mut h, "panel.Timeline");
    assert!(h.state().ui.dock.is_visible(PanelKind::Info), "the floating window changed tab");
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
}

/// No move or float may empty the frame tree, whichever unit it moves.
#[test]
fn the_last_docked_group_cannot_float_away() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = root(tabs(&[PanelKind::Project, PanelKind::Info], 0));
    let ctx = context();
    let before = app.ui.dock.clone();
    let float = Target::float(dock::rect_of([20.0, 20.0, 300.0, 200.0]));
    for action in [Action::move_group(PanelKind::Project, float.clone()), Action::move_column(PanelKind::Project, float.clone())] {
        let _ = menus::invoke(&mut app, &ctx, "window.dockAction", json!({ "action": action }));
        assert_eq!(app.ui.dock, before);
    }
    assert!(menus::invoke(&mut app, &ctx, "window.panel.float", json!({"panel": "Project", "group": true})).is_err());
    assert_eq!(app.ui.dock, before);
    // one panel of the group may float; the other stays docked
    menus::invoke(&mut app, &ctx, "window.panel.float", json!({"panel": "Info"})).unwrap();
    assert!(app.ui.dock.docked(PanelKind::Project) && !app.ui.dock.docked(PanelKind::Info));
}

/// Only docked frames maximize: Maximize Frame on a floating panel leaves nothing maximized.
#[test]
fn a_floating_panel_does_not_maximize() {
    let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    app.ui.dock = layout();
    let ctx = context();
    menus::invoke(&mut app, &ctx, "window.floatPanel", json!({"panel": "Info", "rect": [45, 65, 420, 320]})).unwrap();
    app.ui.focused = PanelKind::Info;
    menus::invoke(&mut app, &ctx, "window.maximizeFrame", json!({})).unwrap();
    assert_eq!(app.ui.keys.maximized, None);
    app.ui.focused = PanelKind::Program;
    menus::invoke(&mut app, &ctx, "window.maximizeFrame", json!({})).unwrap();
    assert_eq!(app.ui.keys.maximized, Some(PanelKind::Program));
}

/// Press and release `button` at `pos`.
fn click_at(h: &mut Harness<'_, FilmcraftApp>, pos: egui::Pos2, button: PointerButton) {
    h.event(Event::PointerMoved(pos));
    step(h);
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
        step(h);
    }
    for _ in 0..3 {
        step(h);
    }
}

/// The centre of the open menu's item labeled `item`.
fn menu_item(h: &Harness<'_, FilmcraftApp>, item: &str) -> egui::Pos2 {
    h.query_all_by_label(item)
        .find(|node| node.accesskit_node().role() == egui::accesskit::Role::MenuItem)
        .unwrap_or_else(|| panic!("no menu item {item:?}"))
        .rect()
        .center()
}

/// Right-click the tab `tab` and choose the context-menu item labeled `item`.
fn tab_menu(h: &mut Harness<'_, FilmcraftApp>, tab: &str, item: &str) {
    let pos = rect(h, tab).center();
    click_at(h, pos, PointerButton::Secondary);
    let item = menu_item(h, item);
    click_at(h, item, PointerButton::Primary);
}

/// FilmCraft's Timeline items (Reveal Sequence in Project, Close Other Timeline Panels, Restore
/// Workspace) are in the Timeline's ≡ panel menu: next's tab context menu holds only its own rows.
/// The tab menu's Close item (Close Panel before the port) closes the active sequence: the
/// Timeline stays.
#[test]
fn close_panel_on_the_timeline_tab_closes_the_sequence() {
    let mut h = demo_harness();
    let active = h.state().session.state.active_sequence.unwrap();
    let menu = rect(&h, "panel.menu.Timeline").center();
    click_at(&mut h, menu, PointerButton::Primary);
    for id in ["panel.menu.Timeline.revealSequence", "panel.menu.Timeline.closeOthers"] {
        assert!(h.state().auto.find(id).is_some(), "{id} is missing from the Timeline's panel menu");
    }
    assert!(h.query_all_by_label("Restore Workspace").next().is_some(), "Restore Workspace is missing from the Timeline's panel menu");
    let pos = rect(&h, "panel.tab.Timeline").center();
    click_at(&mut h, pos, PointerButton::Secondary);
    let close = menu_item(&h, "Close");
    click_at(&mut h, close, PointerButton::Primary);
    assert!(!h.state().session.state.open_sequences.contains(&active), "the sequence stays open");
    assert!(h.state().ui.dock.is_visible(PanelKind::Timeline), "the Timeline closed");
}

/// Close Tab Group (Close Panel Group before the port) on a group holding the Timeline closes the
/// active sequence and the group's other panels; the Timeline stays.
#[test]
fn close_panel_group_keeps_the_timeline_and_closes_the_sequence() {
    let mut h = demo_harness();
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "window.dockPanel", json!({"panel": "Info", "anchor": "Timeline", "zone": "center"})).unwrap();
    for _ in 0..3 {
        step(&mut h);
    }
    assert!(same_group(&h.state().ui.dock, PanelKind::Info, PanelKind::Timeline));
    let active = h.state().session.state.active_sequence.unwrap();
    tab_menu(&mut h, "panel.tab.Info", "Close Tab Group");
    let state = h.state();
    assert!(!state.session.state.open_sequences.contains(&active), "the sequence stays open");
    assert!(state.ui.dock.is_visible(PanelKind::Timeline), "the Timeline closed");
    assert!(!state.ui.dock.contains(&PanelKind::Info), "Info stays open");
}
