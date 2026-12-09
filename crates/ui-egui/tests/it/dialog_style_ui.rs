//! Application-level dialog appearance and ownership across the shared dialog host.
use crate::support::{Drive, builder, demo_session, driver, f32x4, launch, snapshot_dir, start, with_snapshots};
use egui::{Color32, Rect};
use serde_json::json;

driver! { Driver; }

impl Driver {
    fn demo(theme: &str) -> Self {
        let (harness, tx) = launch(demo_session(), with_snapshots(builder()));
        let mut d = start(Self { harness, tx });
        d.ok("ui.set", json!({"theme":theme}));
        d.frames(3);
        d
    }

    fn bounds(&mut self, id: &str) -> Rect {
        let [x, y, w, h] = f32x4(self.expect_rect(id));
        Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
    }

    fn capture(&mut self, name: &str, title: &str) {
        self.snapshot(name, None);
        let tree = self.ok("ui.accessTree", json!({}));
        assert!(tree["nodes"].as_array().unwrap().iter().any(|node| node["role"] == "Heading" && node["name"] == title), "the dialog title remains accessible");
        if let Some(dir) = snapshot_dir() {
            std::fs::write(dir.join(format!("{name}.access.json")), serde_json::to_vec_pretty(&tree).unwrap()).unwrap();
        }
    }

    fn actions(&mut self, title: &str, cancel: &str, accept: &str) {
        let (cancel, accept) = (self.bounds(cancel), self.bounds(accept));
        assert!(cancel.right() <= accept.left(), "the secondary action precedes the primary action");
        assert!(cancel.y_range().intersection(accept.y_range()).span() > 0.0, "actions share a row");
        let text = crate::support::painted_texts(&self.harness).into_iter().find(|text| text.galley.text() == title).expect("painted title");
        let title_at = text.pos + text.galley.size() / 2.0;
        let mut rectangles = Vec::new();
        fn walk(shape: &egui::Shape, out: &mut Vec<egui::epaint::RectShape>) {
            match shape {
                egui::Shape::Rect(rect) => out.push(rect.clone()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
                _ => {}
            }
        }
        for shape in &self.harness.output().shapes {
            walk(&shape.shape, &mut rectangles);
        }
        let frame = rectangles
            .iter()
            .filter(|r| r.fill.a() > 0 && r.rect.contains(title_at) && r.rect.contains(cancel.center()) && r.rect.contains(accept.center()))
            .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
            .expect("dialog surface");
        assert!(frame.corner_radius.nw > 0 && frame.corner_radius.se > 0, "dialog corners stay rounded");
        assert!(cancel.left() - frame.rect.left() > frame.rect.right() - accept.right(), "the action group is aligned to the end edge");
        let button =
            rectangles.iter().rev().find(|r| r.rect.contains(accept.center()) && accept.expand(1.0).contains_rect(r.rect)).expect("primary button fill");
        assert!(button.corner_radius.nw as f32 >= button.rect.height() / 4.0, "primary action has rounded ends");
        assert!(button.fill.b() > button.fill.r(), "the default theme's primary action stays blue: {:?}", button.fill);
        let secondary =
            rectangles.iter().rev().find(|r| r.rect.contains(cancel.center()) && cancel.expand(1.0).contains_rect(r.rect)).expect("secondary button fill");
        assert_ne!(secondary.fill, button.fill, "Cancel retains a distinct secondary appearance");
        assert_ne!(button.fill, Color32::TRANSPARENT);
    }
}

#[test]
fn save_prompt_uses_shared_actions_and_keyboard_cancel_in_both_themes() {
    for theme in ["dark", "light"] {
        let mut d = Driver::demo(theme);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("dialog-demo.fcproj");
        d.exec("file.saveAs", json!({"path":path}));
        let saved = std::fs::read(&path).unwrap();
        d.exec("file.newSequence", json!({"name":"Unsaved sample"}));
        assert!(d.app().session.is_dirty());
        d.menu("file.closeProject");
        d.frames(3);
        d.capture(&format!("shared-save-{theme}"), "Save Project");
        d.actions("Save Project", "closeProject.cancel", "closeProject.save");
        let (cancel, dont, save) = (d.bounds("closeProject.cancel"), d.bounds("closeProject.dontSave"), d.bounds("closeProject.save"));
        assert!(cancel.right() <= dont.left() && dont.right() <= save.left(), "the shared three-action order is Cancel, Don't Save, Save");
        let widget = d.find_element("closeProject.cancel").unwrap()["widgetId"].as_str().unwrap().to_owned();
        assert_eq!(d.find_element("closeProject.save").unwrap()["enabled"], true, "the saved project has an enabled primary action");
        for _ in 0..3 {
            d.ok("ui.key", json!({"key":"Tab"}));
            d.frames(2);
            if d.ok("ui.inspect", json!({}))["keyboardFocus"]["widgetId"] == widget {
                break;
            }
        }
        assert_eq!(d.ok("ui.inspect", json!({}))["keyboardFocus"]["widgetId"], widget, "Tab moves keyboard focus to Cancel");
        d.capture(&format!("shared-save-{theme}"), "Save Project");
        d.ok("ui.key", json!({"key":"Space"}));
        d.frames(3);
        assert!(d.find_element("closeProject.save").is_none(), "keyboard Cancel closes the prompt");
        assert!(d.app().session.is_dirty(), "Cancel preserves unsaved work");
        assert_eq!(std::fs::read(&path).unwrap(), saved, "Cancel does not overwrite the saved project");
    }
}

#[test]
fn frame_export_inherits_actions_and_disabled_export_keeps_cancel_available() {
    for theme in ["dark", "light"] {
        let mut d = Driver::demo(theme);
        d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
        d.frames(3);
        d.capture(&format!("shared-export-{theme}"), "Export Frame");
        d.actions("Export Frame", "exportFrame.cancel", "exportFrame.export");
        d.capture(&format!("shared-export-{theme}"), "Export Frame");
        d.click("exportFrame.name");
        d.ok("ui.key", json!({"key":"Cmd+A"}));
        d.ok("ui.key", json!({"key":"Backspace"}));
        d.frames(2);
        assert_eq!(d.find_element("exportFrame.export").unwrap()["enabled"], false);
        assert_eq!(d.find_element("exportFrame.cancel").unwrap()["enabled"], true);
        d.ok("ui.key", json!({"key":"Enter"}));
        d.frames(2);
        assert!(d.find_element("exportFrame.name").is_some(), "Enter cannot submit an invalid export");
        d.capture(&format!("shared-export-disabled-{theme}"), "Export Frame");
        d.ok("ui.key", json!({"key":"Escape"}));
        d.frames(3);
        assert!(d.find_element("exportFrame.name").is_none(), "Escape still cancels with Export disabled");
    }
}

#[test]
fn project_colors_share_dialog_chrome_and_close_without_changing_swatches() {
    for theme in ["dark", "light"] {
        let mut d = Driver::demo(theme);
        let before = d.app().session.project.to_json();
        d.ok("ui.panel.show", json!({"panel":"Markers"}));
        d.frames(3);
        d.click("markers.manageColors");
        d.frames(3);
        d.capture(&format!("shared-colors-{theme}"), "Project Colors");
        d.actions("Project Colors", "palette.add", "palette.close");
        d.click("palette.close");
        assert!(d.find_element("palette.add").is_none());
        assert_eq!(d.app().session.project.to_json(), before, "appearance and closing do not edit saved colors");
    }
}
