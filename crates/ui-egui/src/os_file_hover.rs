//! Files dragged in from another app. macOS reports that files hover over the window and that they were dropped, but
//! sends no pointer motion while they are held, so egui keeps the pointer where it was before the drag came in and the
//! part under the files (a folder of the Project panel) never takes them: they went to the folder that was open. While
//! files hover or drop and the frame brings no pointer motion of its own, the pointer is read from the OS.

use std::time::Duration;

/// Where the pointer is on the screen, in points from the top-left of the main display (the coordinates egui reports
/// the window's own position in, before its zoom), or `None`.
pub type ScreenPointer = fn() -> Option<egui::Pos2>;

/// No answer: this crate asks no OS. The desktop app sets [`crate::FilmcraftApp::os_pointer`] to the OS's answer.
#[must_use]
pub fn no_pointer() -> Option<egui::Pos2> {
    None
}

/// Feeds the pointer `screen` reports into `raw` while files hover over or drop on its window, and keeps frames coming
/// while they hover, so what is under them follows the pointer.
pub(crate) fn follow(ctx: &egui::Context, raw: &mut egui::RawInput, screen: ScreenPointer) {
    if raw.hovered_files.is_empty() && raw.dropped_files.is_empty() {
        return;
    }
    if raw.events.iter().any(|event| matches!(event, egui::Event::PointerMoved(_))) {
        return;
    }
    let Some(window) = raw.viewports.get(&raw.viewport_id).and_then(|viewport| viewport.inner_rect) else { return };
    let Some(at) = screen() else { return };
    // the window's position is in UI points (zoom applied), the screen's in plain points
    let zoom = ctx.zoom_factor().max(f32::EPSILON);
    raw.events.push(egui::Event::PointerMoved(egui::pos2(at.x / zoom, at.y / zoom) - window.min.to_vec2()));
    if !raw.hovered_files.is_empty() {
        ctx.request_repaint_after(Duration::from_millis(30));
    }
}
