//! Fonts installed while FilmCraft is open: the Font pickers list them, and the titles that waited
//! for one are drawn with it (#5083).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use craft::font_catalog::app::{OnChange, on_activated};
use egui::{Context, Id};

use crate::FilmcraftApp;

/// The font catalog changed since the app last asked.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// The app to wake when it does.
static APP: OnceLock<Context> = OnceLock::new();
/// How often a change that waits for a job looks whether it is done.
const AFTER_A_JOB: Duration = Duration::from_millis(150);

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
        self.fonts_changed |= CHANGED.swap(false, Ordering::AcqRel);
        if !self.fonts_changed || !filmcraft_text::fonts::system_scanned() {
            return;
        }
        if self.session.jobs_running() {
            // An export keeps its fonts: look again once it is done.
            ctx.request_repaint_after(AFTER_A_JOB);
            return;
        }
        self.fonts_changed = false;
        self.session.refresh_fonts();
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

    /// Fonts that change during a job wait for its end, and the app wakes up for them by itself.
    #[test]
    fn new_fonts_wait_for_a_running_job() {
        use filmcraft_engine::{Job, JobKind, Session};
        filmcraft_text::fonts::scan_system();
        let ctx = Context::default();
        let mut app = FilmcraftApp::new(Session::default(), &ctx);
        let job = Job::new(1, "Export".into(), JobKind::Other);
        app.session.jobs.push(job.clone());
        app.fonts_changed = true;

        let pass = |app: &mut FilmcraftApp| {
            let mut output = ctx.run_ui(Default::default(), |ui| app.tick_fonts(ui.ctx()));
            output.textures_delta.clear();
            output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
        };
        for _ in 0..3 {
            pass(&mut app);
        }
        assert!(pass(&mut app) <= AFTER_A_JOB, "the app looks again by itself");
        assert!(app.fonts_changed);

        job.progress.finished.store(true, Ordering::Relaxed);
        pass(&mut app);
        assert!(!app.fonts_changed);
    }
}
