//! The Timeline's empty state (tl.A7): shown while no sequence is open. It offers the demo project and
//! takes project items and files to make the first sequence.

use craft::theme::Variant;
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Stack;
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::runtime::drag::{DropZone, OsFiles, zone_target};
use egui::Ui;
use serde_json::json;

use super::drops::{self, EmptyDrop};
use crate::FilmcraftApp;
use crate::drag::DragPayload;

/// Shows the empty-state body and registers its drop zones, one per payload type.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut Ui) {
    let room = ui.available_rect_before_wrap();
    let has_sequence = app.session.project.items.values().any(|i| matches!(i.kind, filmcraft_project::ItemKind::Sequence(_)));
    let mut open_demo = false;
    Stack::new().show(ui, |ui, _| {
        Notice::new(Tone::Neutral, tl!("Drop media here to create sequence.")).layout(NoticeLayout::Centred).show(ui);
        let demo = Button::new(tl!("Open Demo Project")).variant(Variant::PRIMARY).automation_key("timeline.openDemo").show(ui);
        open_demo = demo.clicks > 0;
        if has_sequence {
            Text::new(tl!("Double-click a sequence in the Project panel to open it here.")).shade(Shade::Muted).show(ui);
        }
    });
    if open_demo && let Err(e) = app.session.execute("file.openDemoProject", json!({})) {
        app.ui.status = e.to_string();
    }
    // the zones are named every pass the body shows, so a drop released over it always has a target
    let owner = ui.scope_id().with("timeline-empty-drops");
    let zone = || DropZone::new(ui.layer_id(), room);
    let target = drops::empty_rule(room, app.session.prefs.timeline.drop_import_to_timeline);
    let items: Option<EmptyDrop> = zone_target::<DragPayload, _>(ui, owner.with("items"), zone(), &target);
    let files: Option<EmptyDrop> = zone_target::<OsFiles, _>(ui, owner.with("files"), zone(), &target);
    if let Some(drop) = items.or(files) {
        drops::empty_apply(app, ui.ctx(), drop);
    }
}
