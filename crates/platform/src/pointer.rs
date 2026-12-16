//! Where the mouse pointer is on the screen, asked of the OS.
//!
//! macOS reports files dragged in from another app as hovering over a window and as dropped on it, but sends no pointer
//! motion while they are held, so the window does not know which of its parts the files are over. The app asks here
//! instead while a drag of files is under way.

/// The pointer's position on the screen, in points from the top-left corner of the main display: the coordinates the
/// window's own position is reported in. `None` where the OS is not asked (anywhere but macOS) or does not answer.
#[cfg(target_os = "macos")]
#[must_use]
pub fn screen_location() -> Option<(f64, f64)> {
    use objc2_core_graphics::CGEvent;
    // an event made from nothing carries the pointer's current location, already flipped to a top-left origin
    let event = CGEvent::new(None)?;
    let at = CGEvent::location(Some(&event));
    (at.x.is_finite() && at.y.is_finite()).then_some((at.x, at.y))
}

/// The pointer's position on the screen; asked only on macOS.
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn screen_location() -> Option<(f64, f64)> {
    None
}
