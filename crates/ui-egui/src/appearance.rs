//! The window's theme, fonts and root environment, from the suite's accepted selection.

#![allow(dead_code)] // P3(shell-w16): sh.A16, no reader yet

use craft_theme::{Mode, ThemeId};
use craft_ui::fonts::{I18nScripts, UiFonts};
use craft_ui::runtime::env::{RootEnv, SystemState};

/// The root environment for the suite store's accepted selection and the system's appearance.
pub fn root_env(selection: &craft::theme_store::Accepted, system: &SystemState) -> RootEnv {
    let _ = (selection, system);
    todo!("sh.A16")
}

/// The interface fonts for the interface language `ui_language`.
pub fn fonts<'a>(scripts: &'a I18nScripts, ui_language: &str) -> UiFonts<'a> {
    let _ = (scripts, ui_language);
    todo!("sh.A16")
}

/// Whether the installed fonts cover the language `code`.
pub fn covers_language(ctx: &egui::Context, code: &str) -> bool {
    let _ = (ctx, code);
    todo!("sh.A16")
}

/// The theme and mode a saved theme name stands for.
pub fn theme_for(saved: &str) -> (ThemeId, Mode) {
    let _ = saved;
    todo!("sh.A16")
}
