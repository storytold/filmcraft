//! Active application lookup for capture scene triggers. On macOS this reads the frontmost
//! application from AppKit (no Accessibility permission needed for id and name) and the title of
//! its frontmost normal window from CoreGraphics' window list (window names require Screen
//! Recording permission on macOS; without it the title is `None` and title-only triggers simply
//! do not fire). Other systems have no implementation yet and return `None`, which disables
//! automatic triggers with no error.

/// The application currently in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveAppInfo {
    /// Bundle identifier when available, else the localized name.
    pub id: String,
    pub name: String,
    pub window_title: Option<String>,
}

/// The frontmost application on macOS; `None` elsewhere or when AppKit has none.
pub fn active_app() -> Option<ActiveAppInfo> {
    #[cfg(target_os = "macos")]
    {
        imp::active_app()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Whether active-application scene triggers can be evaluated on this system.
pub fn available() -> bool {
    cfg!(target_os = "macos")
}

/// Why active-application triggers cannot switch scenes, or `Ok(())`.
pub fn availability() -> Result<(), String> {
    if available() {
        Ok(())
    } else if cfg!(target_os = "windows") {
        Err("automatic scene triggers need the Windows foreground-window API binding, not built yet".into())
    } else if cfg!(target_os = "linux") {
        Err("automatic scene triggers need an X11/Wayland focused-window binding, not built yet".into())
    } else {
        Err("automatic scene triggers are not available on this system".into())
    }
}

/// Choose the frontmost normal (layer 0) window title owned by `pid`, from window-list entries
/// `(owner pid, layer, title)` in front-to-back order. Split out so the selection is testable.
pub(crate) fn pick_window_title(windows: &[(i32, i64, Option<String>)], pid: i32) -> Option<String> {
    windows
        .iter()
        .find(|(owner, layer, title)| *owner == pid && *layer == 0 && title.as_deref().is_some_and(|t| !t.trim().is_empty()))
        .and_then(|(_, _, title)| title.clone())
}

#[cfg(target_os = "macos")]
mod imp {
    use super::ActiveAppInfo;
    use super::pick_window_title;

    use objc2_app_kit::NSWorkspace;
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
    use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowLayer, kCGWindowName, kCGWindowOwnerPID};

    pub(super) fn active_app() -> Option<ActiveAppInfo> {
        let workspace = NSWorkspace::sharedWorkspace();
        let app = workspace.frontmostApplication()?;
        let name = app.localizedName().map(|s| s.to_string()).unwrap_or_default();
        let bundle = app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default();
        let id = if bundle.is_empty() { name.clone() } else { bundle };
        if id.is_empty() {
            return None;
        }
        if name.is_empty() && id.is_empty() {
            return None;
        }
        let pid = app.processIdentifier();
        Some(ActiveAppInfo { id, name, window_title: front_window_title(pid) })
    }

    fn front_window_title(pid: i32) -> Option<String> {
        let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
        let windows = CGWindowListCopyWindowInfo(options, 0)?;
        // SAFETY: CGWindowListCopyWindowInfo returns a CFArray of CFDictionary entries; every
        // entry is a CFType, and CFArray<CFType> has the same representation as the untyped array.
        let windows: CFRetained<CFArray<CFType>> = unsafe { CFRetained::cast_unchecked(windows) };
        let mut candidates = Vec::with_capacity(windows.len());
        for index in 0..windows.len() {
            let Some(item) = windows.get(index) else { continue };
            let Ok(dict) = item.downcast::<CFDictionary>() else { continue };
            // SAFETY: CGWindowListCopyWindowInfo documents every array element as a CFDictionary
            // with CFString keys and CFType values; the dictionary stays retained by `item`.
            let dict: &CFDictionary<CFString, CFType> = unsafe { dict.cast_unchecked() };
            // SAFETY: these are immutable framework string constants valid for the process lifetime.
            let (pid_key, layer_key, name_key) = unsafe { (kCGWindowOwnerPID, kCGWindowLayer, kCGWindowName) };
            let owner = dict.get(pid_key).and_then(|v| v.downcast::<CFNumber>().ok()).and_then(|n| n.as_i32()).unwrap_or(-1);
            let layer = dict.get(layer_key).and_then(|v| v.downcast::<CFNumber>().ok()).and_then(|n| n.as_i32()).unwrap_or(-1);
            let title = dict.get(name_key).and_then(|v| v.downcast::<CFString>().ok()).map(|s| s.to_string());
            candidates.push((owner, i64::from(layer), title));
        }
        pick_window_title(&candidates, pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_frontmost_normal_window_title_of_the_application() {
        let windows = vec![
            (99, 0, Some("Other app".to_string())),
            (7, 3, Some("Floating panel".to_string())),
            (7, 0, None),
            (7, 0, Some("Document — Editor".to_string())),
            (7, 0, Some("Background window".to_string())),
        ];
        assert_eq!(pick_window_title(&windows, 7).as_deref(), Some("Document — Editor"));
        assert_eq!(pick_window_title(&windows, 8), None);
        assert_eq!(pick_window_title(&[], 7), None);
    }
}
