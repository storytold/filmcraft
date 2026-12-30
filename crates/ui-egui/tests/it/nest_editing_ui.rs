//! Headless UI tests of editing with nested sequences: the nest toggle button, Reveal in Project
//! and the clip menu's Multi-Camera submenu.

use crate::support::{Drive, Launch, current_crumb, disclosure_click, driver};
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::json;

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

#[test]
fn the_nest_button_toggles_how_sequences_are_edited_in() {
    let mut d = Driver::demo();
    assert!(!d.app().session.state.sequences_as_clips, "on by default: sequences nest");
    d.click("timeline.toggle.nest");
    assert!(d.app().session.state.sequences_as_clips);
    d.click("timeline.toggle.nest");
    assert!(!d.app().session.state.sequences_as_clips);
}

#[test]
fn reveal_in_project_shows_the_clips_item_in_the_project_panel() {
    use filmcraft_engine::project_panel::ViewMode;
    for mode in [ViewMode::List, ViewMode::Icon, ViewMode::Freeform] {
        let mut d = Driver::demo();
        d.app().session.prefs.project_panel.view.mode = mode;
        let (clip, item) = {
            let it = &d.app().session.active_sequence().unwrap().video_tracks[0].items[2];
            (it.id.0, it.item)
        };
        let bin = d.app().session.project.root.parent_of(item).expect("the demo keeps its footage in a bin").0;
        let bin_name = d.app().session.project.root.find_bin(filmcraft_project::BinId(bin)).unwrap().name.clone();
        // A search hides the item before the Project panel is closed.
        d.ok("ui.panel.show", json!({"panel": "Project"}));
        d.click("project.search");
        d.ok("ui.type", json!({"text": "no such thing"}));
        d.frames(2);
        assert!(!d.has(&format!("project.item.{}", item.0)));
        d.app().ui.dock.apply(craft_behavior::dock::Action::close(PanelKind::Project)).unwrap();
        d.frames(2);
        d.exec("clip.revealInProject", json!({"clip": clip}));
        d.frames(3);
        assert!(filmcraft_ui_egui::dock::LayoutExt::is_visible(&d.app().ui.dock, PanelKind::Project), "{mode:?}");
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
        let search = tree.find_key("project.search").into_iter().next().expect("search field");
        assert!(tree.value_of(search).expect("search value").is_empty());
        assert_eq!(d.app().session.state.project_selection, vec![item]);
        if mode == ViewMode::List {
            // the list shows the tree with the item's bin opened
            let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
            let node = tree.find_key(&format!("project.bin.{bin}")).into_iter().next().expect("bin row");
            assert_eq!(tree.expanded_of(node), Some(true));
        } else {
            // icons show one bin at a time: the panel is inside the item's bin
            assert_eq!(current_crumb(&d.harness, "project.breadcrumb"), Some(bin_name.clone()), "{mode:?}");
        }
        assert!(d.has(&format!("project.item.{}", item.0)), "{mode:?}: the item is on show");
    }
}

/// Whether the selected row or card is visible in the Project panel.
fn revealed_on_show(d: &mut Driver, item: u64) -> bool {
    let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
    let nodes = tree.find_key(&format!("project.item.{item}"));
    let Some(&node) = nodes.first() else { return false };
    let Some(bounds) = tree.bounds_of(node) else { return false };
    let panels = tree.find_key("panel.Project");
    let Some(panel) = panels.first().and_then(|p| tree.bounds_of(*p)) else { return false };
    tree.selected_of(node) == Some(true) && bounds.intersects(panel)
}

#[test]
fn reveal_in_project_scrolls_to_and_selects_a_clip_in_an_open_folder() {
    // #4760: with the folder already open, Reveal in Project selected the source item but left the
    // panel where it was, so a row or card out of sight never showed as selected
    use filmcraft_engine::project_panel::ViewMode;
    for mode in [ViewMode::List, ViewMode::Icon] {
        let mut d = Driver::demo();
        d.app().session.prefs.project_panel.view.mode = mode;
        let (clip, item) = {
            let it = d.app().session.active_sequence().unwrap().video_tracks[0].items.last().unwrap();
            (it.id.0, it.item)
        };
        if mode == ViewMode::List {
            // the clip's media sits in a folder below the others, and every folder is open
            let bin = d.exec("file.newBin", json!({"name": "Transfers"}))["bin"].as_u64().unwrap();
            d.exec("project.moveToBin", json!({"items": [item.0], "bin": bin}));
            let bins: Vec<u64> = d
                .app()
                .session
                .project
                .root
                .children
                .iter()
                .filter_map(|c| if let filmcraft_project::BinEntry::Bin(b) = c { Some(b.id.0) } else { None })
                .collect();
            d.frames(3);
            // the last folder first: an opened folder pushes only the rows below it down
            for bin in bins.into_iter().rev() {
                let at = disclosure_click(&d.harness, &format!("project.bin.{bin}")).expect("a disclosure on the folder's row");
                d.ok("ui.click", at);
                d.frames(2);
                let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
                let node = tree.find_key(&format!("project.bin.{bin}")).into_iter().next().expect("bin row");
                assert_eq!(tree.expanded_of(node), Some(true));
            }
        } else {
            // large cards, one to a row, with the panel already inside the clip's folder
            d.app().session.prefs.project_panel.view.icon_size = 300.0;
            let bin = d.app().session.project.root.parent_of(item).unwrap().0;
            d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
        }
        // the item is out of sight: selecting it does not show it
        d.exec("project.select", json!({"items": [item.0]}));
        d.frames(3);
        assert!(!revealed_on_show(&mut d, item.0), "{mode:?}: the test needs the item out of sight");
        d.exec("project.select", json!({"items": []}));
        d.frames(2);

        d.ok("ui.click", json!({"id": format!("timeline.clip.{clip}"), "button": "right"}));
        d.frames(3);
        d.click("timeline.clipMenu.clip.revealInProject");
        d.frames(4);
        assert_eq!(d.app().session.state.project_selection, vec![item], "{mode:?}");
        assert!(revealed_on_show(&mut d, item.0), "{mode:?}: the panel scrolls to the selected item");
    }
}

#[test]
fn the_clip_menu_offers_multi_camera_and_reveal_in_project() {
    let mut d = Driver::demo();
    let (clip, item) = {
        let it = &d.app().session.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.item)
    };
    d.ok("ui.click", json!({"id": format!("timeline.clip.{clip}"), "button": "right"}));
    d.frames(3);
    assert!(d.has("timeline.clipMenu.clip.multicam"));
    assert!(d.has("timeline.clipMenu.clip.revealInProject"));
    d.click("timeline.clipMenu.clip.revealInProject");
    assert_eq!(d.app().session.state.project_selection, vec![item]);
}

/// Reveal in Project from a Project panel that shows another bin: an open bin tab, a list rooted in a sibling bin and
/// a selected bin all give way, so the project's own tab shows the item alone selected.
#[test]
fn reveal_in_project_leaves_another_bins_tab_list_root_and_selection() {
    use filmcraft_engine::project_panel::ViewMode;
    use filmcraft_ui_egui::panels::project::ProjectKey;
    let mut d = Driver::demo();
    d.app().session.prefs.project_panel.view.mode = ViewMode::List;
    let (clip, item) = {
        let it = &d.app().session.active_sequence().unwrap().video_tracks[0].items[2];
        (it.id.0, it.item)
    };
    let other = d.exec("file.newBin", json!({"name": "Elsewhere"}))["bin"].as_u64().unwrap();
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": other, "how": "newTab"}}));
    d.frames(2);
    assert!(d.app().ui.project_panel.active_tab.is_some(), "the bin's tab is in front");
    d.app().ui.project_panel.main.shown = Some(ProjectKey::Bin(other));
    d.app().ui.project_panel.selected_bin = Some(other);
    d.exec("clip.revealInProject", json!({"clip": clip}));
    d.frames(3);
    let pp = &d.app().ui.project_panel;
    assert_eq!(pp.active_tab, None, "the project's own tab shows the item");
    assert_eq!(pp.main.shown, None, "the list starts from the project's top");
    assert_eq!(pp.selected_bin, None, "the bin selected before is not selected beside the item");
    assert!(d.has(&format!("project.item.{}", item.0)), "the item is on show");
}
