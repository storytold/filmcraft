//! The menu bar model: the nine menus built from the app's state, and the per-pass sync of the
//! menu bar the framework draws and the native menu (sh.A3).

use crate::FilmcraftApp;

/// The menu bar of the app's current state.
#[allow(dead_code)] // P3(shell-w9): sh.A3
pub(crate) fn build(app: &FilmcraftApp) -> craft::menu::MenuBar {
    let _ = app;
    todo!("sh.A3")
}

/// Runs the keymap, command states and text-editing gate into the menu bar, syncs the held
/// native menu on every OS (creating one on macOS when none is held) and invokes the clicked
/// rows through `menus::invoke`.
#[allow(dead_code)] // P3(shell-w9): sh.A3
pub(crate) fn sync(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("sh.A3")
}
