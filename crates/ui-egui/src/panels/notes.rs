//! Project notes, edited as undoable typing gestures.

use craft::behavior::EditEvent;
use craft::ui::contract::{Bind, Props as _, Show as _, Sizing};
use craft::ui::text::TextField;
use serde_json::json;

use crate::FilmcraftApp;

/// Shows the project notes editor.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    // The field sits inside the theme's panel padding, as production inset its notes well from the panel's edge.
    let rect = ui.max_rect();
    let ui = &mut super::padded_body(ui, rect);
    let mut text = app.session.project.notes.clone();
    let output = TextField::new(tl!("Project Notes"), Bind::bound(&mut text))
        .placeholder(tl!("Notes for this project: to-dos, instructions, frame numbers… Saved with the project."))
        .lines(2)
        .max_lines(2)
        .sizing(Sizing::Fill)
        .escape_keeps()
        .automation_key("notes.text")
        .show(ui);
    for event in &output.events {
        let value = match event {
            EditEvent::Update { value, .. } => value,
            EditEvent::Set { after, .. } | EditEvent::Commit { after, .. } => after,
            _ => &text,
        };
        let key = format!("notes:{}", event.id().map_or(0, |id| id.0));
        if let Err(error) = crate::value_edit::run(app, event, "project.setNotes", json!({"text": value}), &key) {
            app.ui.status = error;
        }
    }
}
