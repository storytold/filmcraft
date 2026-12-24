//! Fonts installed while FilmCraft is open: the Font pickers list them, and the titles that waited
//! for one are drawn with it (#5083).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use craft::font_catalog::app::{OnChange, on_activated};
use egui::{Context, Id};

use crate::FilmcraftApp;

/// The font catalog changed since the app last looked.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// The app to wake when it does.
static APP: OnceLock<Context> = OnceLock::new();

/// Tells the app that the font catalog changed; the catalog calls it on a worker thread.
pub(crate) fn on_change() -> OnChange {
    Arc::new(|_| {
        CHANGED.store(true, Ordering::Release);
        if let Some(ctx) = APP.get() {
            ctx.request_repaint();
        }
    })
}

impl FilmcraftApp {
    /// Looks for new fonts when the app comes to the front, and hands the ones found to the titles.
    pub(crate) fn tick_fonts(&mut self, ctx: &Context) {
        APP.get_or_init(|| ctx.clone());
        if came_to_front(ctx) {
            on_activated();
        }
        // Titles look for fonts when the first one is drawn: before that, none waits for a font.
        let ready = filmcraft_text::fonts::system_scanned() && !self.session.jobs_running();
        if ready && CHANGED.swap(false, Ordering::AcqRel) {
            self.session.refresh_fonts();
        }
    }
}

/// Whether one of the app's windows got the focus and none had it in the last pass.
fn came_to_front(ctx: &Context) -> bool {
    let focused = ctx.input(|i| i.focused || i.raw.viewports.values().any(|v| v.focused == Some(true)));
    let had_focus = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or(Id::unique("newFonts.focused"), false), focused));
    focused && !had_focus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_comes_to_the_front_once_per_activation() {
        let ctx = Context::default();
        let mut seen = Vec::new();
        for focused in [true, true, false, true] {
            let input = egui::RawInput { focused, ..Default::default() };
            ctx.run_ui(input, |ui| seen.push(came_to_front(ui.ctx()))).textures_delta.clear();
        }
        assert_eq!(seen, [true, false, false, true]);
    }
}
