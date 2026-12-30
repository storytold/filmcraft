//! Per-platform capture capability report: what each backend really offers on this host, with a
//! clear reason when it does not. The Capture panel and `capture.status` use these to disable
//! controls instead of showing switches that do nothing.

/// One capture capability and whether it is usable here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureCapability {
    pub id: &'static str,
    pub available: bool,
    pub reason: Option<String>,
}

fn cap(id: &'static str, available: bool, reason: &str) -> CaptureCapability {
    CaptureCapability { id, available, reason: (!available).then(|| reason.to_string()) }
}

/// The capture capabilities on the running system.
pub fn capabilities() -> Vec<CaptureCapability> {
    let list = vec![
        cap("screen", cfg!(target_os = "macos"), "native screen/window capture is only implemented on macOS; the synthetic test pattern works everywhere"),
        cap(
            "systemAudio",
            crate::system_audio::available(),
            "system audio capture needs ScreenCaptureKit on macOS (WASAPI on Windows and PipeWire/X11 on Linux are not built yet)",
        ),
        cap(
            "camera",
            cfg!(target_os = "macos"),
            "native camera capture uses AVFoundation on macOS; Windows Media Foundation and Linux V4L2 backends are not built yet",
        ),
        cap(
            "cursor",
            cfg!(target_os = "macos"),
            "system pointer and keyboard observation uses the macOS event tap; Windows hooks and X11/XRecord/Wayland portals are not built yet",
        ),
        cap(
            "hotkeys",
            cfg!(target_os = "macos"),
            "global capture shortcuts use the macOS hotkey registration; RegisterHotKey on Windows and X11/portal grab on Linux are not built yet",
        ),
        match crate::camera_matte::availability() {
            Ok(()) => CaptureCapability { id: "cameraMatte", available: true, reason: None },
            Err(reason) => CaptureCapability { id: "cameraMatte", available: false, reason: Some(reason) },
        },
        match crate::active_app::availability() {
            Ok(()) => CaptureCapability { id: "activeApp", available: true, reason: None },
            Err(reason) => CaptureCapability { id: "activeApp", available: false, reason: Some(reason) },
        },
        cap(
            "activeAppWindowTitle",
            cfg!(target_os = "macos"),
            "window titles for scene triggers use the macOS window list (Screen Recording permission needed); other platforms are not built yet",
        ),
        cap(
            "gpuPipeline",
            cfg!(target_os = "macos") && crate::capture_gpu::metal_available(),
            "zero-copy Metal composition needs macOS and a Metal device; the CPU compositor stays available",
        ),
    ];
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_report_has_unique_ids_and_reasons_for_missing_features() {
        let list = capabilities();
        let mut ids = std::collections::HashSet::new();
        for c in &list {
            assert!(ids.insert(c.id), "duplicate capability {}", c.id);
            if !c.available {
                assert!(c.reason.as_deref().is_some_and(|r| !r.is_empty()), "{} needs a reason", c.id);
            }
        }
        assert!(list.iter().any(|c| c.id == "screen"));
    }
}
