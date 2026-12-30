//! Camera person matte capability and conversion helpers for the capture background effect.
//!
//! The matte sidecar format is written by the capture recorder as `<camera movie>.matte`: magic
//! `FCMT`, version 1, little-endian `width`, `height`, `fps` (u32 each) followed by one 8-bit
//! sample per camera pixel per frame (255 subject, 0 background). The CPU renderer applies it
//! (`filmcraft-render`'s `camera_matte` module).
//!
//! Real person segmentation needs the OS Vision framework on macOS (and equivalents elsewhere).
//! No Vision binding is linked in this build, so [`availability`] reports that reason clearly
//! instead of pretending the feature works; synthetic test backends and sidecar rendering still
//! exercise the full pipeline in headless runs.

/// Why camera person segmentation is unavailable on this machine, or `Ok(())` when it can run.
pub fn availability() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Err("camera background matte is not available: macOS Vision person segmentation is not linked in this build".into())
    }
    #[cfg(target_os = "windows")]
    {
        Err("camera background matte is not available: Windows person segmentation is not linked in this build".into())
    }
    #[cfg(target_os = "linux")]
    {
        Err("camera background matte is not available: no Linux person segmentation backend is installed".into())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err("camera background matte is not supported on this system".into())
    }
}

/// The matte sidecar header for `width × height` at `fps`.
pub fn sidecar_header(width: u32, height: u32, fps: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(17);
    out.extend_from_slice(b"FCMT");
    out.push(1);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&fps.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_header_layout_is_stable() {
        let h = sidecar_header(640, 360, 30);
        assert_eq!(h.len(), 17);
        assert_eq!(&h[0..4], b"FCMT");
        assert_eq!(h[4], 1);
        assert_eq!(u32::from_le_bytes([h[5], h[6], h[7], h[8]]), 640);
        assert_eq!(u32::from_le_bytes([h[9], h[10], h[11], h[12]]), 360);
        assert_eq!(u32::from_le_bytes([h[13], h[14], h[15], h[16]]), 30);
    }

    #[test]
    fn availability_reports_a_reason_when_unavailable() {
        if let Err(reason) = availability() {
            assert!(!reason.is_empty());
        }
    }
}
