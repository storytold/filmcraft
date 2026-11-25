//! Project Settings dialogs.

#![allow(dead_code)] // P3(dialogs-w6): dg.A4, no reader yet

use serde_json::Value;

use crate::FilmcraftApp;

/// Open the Project Settings dialog the menu item `menu_id` names.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, menu_id: &str) -> Result<Value, String> {
    let _ = (app, ctx, menu_id);
    todo!("dg.A4")
}
