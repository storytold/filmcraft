//! Bring the window forward for the control channel without taking keyboard focus.
//!
//! Occluded macOS windows stop running egui's `ui` pass, so UI-level control requests (synthetic
//! input, screenshots) need the window on screen. Activating the app for that
//! (`ViewportCommand::Focus`) steals keyboard focus from whatever the user is typing in, and their
//! keystrokes then land in FilmCraft as shortcuts. `orderFrontRegardless` orders the window to the
//! front without activating the app, so the key window (and the user's focus) stays where it is.

/// Order the app's windows to the front without activating the app (macOS). Returns whether it
/// did anything; elsewhere the caller only requests a repaint.
pub fn raise_without_focus() -> bool {
    #[cfg(target_os = "macos")]
    {
        let Some(mtm) = objc2::MainThreadMarker::new() else { return false };
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        let windows = app.windows();
        for w in windows.iter() {
            if w.isVisible() || w.isMiniaturized() {
                w.orderFrontRegardless();
            }
        }
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Raises all visible FilmCraft windows together when the user returns to FilmCraft from another
/// macOS application, so undocked floating panel windows come back on top of both the other app
/// and the main editor window instead of staying buried behind them.
pub struct ActivationRaiser {
    #[cfg(target_os = "macos")]
    was_active: bool,
}

impl ActivationRaiser {
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            was_active: true,
        }
    }

    pub fn poll(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let Some(mtm) = objc2::MainThreadMarker::new() else { return };
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            let active = app.isActive();
            if !active {
                self.was_active = false;
                return;
            }
            if self.was_active {
                return;
            }
            self.was_active = true;
            let windows = app.windows();
            let normal: Vec<_> = windows.iter().filter(|w| w.isVisible() && !w.isMiniaturized() && w.level() == 0).collect();
            if normal.len() < 2 {
                return;
            }
            let main_win = app.mainWindow();
            let key_win = app.keyWindow();
            let main_idx = main_win.as_deref().and_then(|m| normal.iter().position(|w| std::ptr::eq(&**w, m)));
            let key_idx = key_win.as_deref().and_then(|k| normal.iter().position(|w| std::ptr::eq(&**w, k)));
            for idx in raise_order(normal.len(), main_idx, key_idx) {
                normal[idx].orderFront(None);
            }
        }
    }
}

/// Compute the back-to-front `orderFront` sequence when raising `count` visible normal windows on
/// app activation: main window first (so undocked floating windows stay above it), then other
/// floating windows, then the key floating window last if the user clicked directly into one.
#[cfg(any(target_os = "macos", test))]
fn raise_order(count: usize, main_idx: Option<usize>, key_idx: Option<usize>) -> Vec<usize> {
    if count < 2 {
        return Vec::new();
    }
    let mut order = Vec::with_capacity(count);
    if let Some(m) = main_idx.filter(|&m| m < count) {
        order.push(m);
    }
    for i in 0..count {
        if Some(i) != main_idx && Some(i) != key_idx {
            order.push(i);
        }
    }
    if let Some(k) = key_idx.filter(|&k| k < count && Some(k) != main_idx) {
        order.push(k);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::raise_order;

    #[test]
    fn activation_order_places_floating_windows_above_main_and_key_window_last() {
        // Single window: nothing to reorder.
        assert!(raise_order(1, Some(0), Some(0)).is_empty());
        // Clicked main window (0) with two undocked floating windows (1, 2): main first, floats on top.
        assert_eq!(raise_order(3, Some(0), Some(0)), vec![0, 1, 2]);
        // Clicked floating window (1): main (0) first, other float (2) next, clicked float (1) frontmost.
        assert_eq!(raise_order(3, Some(0), Some(1)), vec![0, 2, 1]);
    }
}
