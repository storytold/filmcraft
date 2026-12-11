//! Luminance of the output showing one native viewport.

use super::RenderState;
use core::time::Duration;
use std::time::Instant;

pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct WindowHdr {
    last_read: Option<Instant>,
    pub(super) headroom: Option<f32>,
    /// SDR white in scRGB units, or in nits for a PQ surface.
    pub(super) white: f32,
    /// Display SDR reference white level in nits, if reported by the OS/display.
    pub(super) white_nits: Option<f32>,
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    wayland: crate::wayland_hdr::OutputQuery,
    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    metadata_submitted: core::cell::Cell<bool>,
}

impl Default for WindowHdr {
    fn default() -> Self {
        Self {
            last_read: None,
            headroom: None,
            white: 1.0,
            white_nits: None,
            #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
            wayland: Default::default(),
            #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
            metadata_submitted: core::cell::Cell::new(false),
        }
    }
}

/// Choose the presentation white scale for the frame currently being painted.
///
/// On a surface's initial read (`!had_prior_read`), use `current_white` immediately so the first
/// frame matches startup headroom / PQ white instead of flashing at `1.0`. Once an earlier frame
/// has published headroom to `RenderState`, keep `prev_white` for the already-built frame so UI
/// primitives and callbacks never mix previous headroom with newly refreshed `white`; the
/// immediate repaint requested on change then applies both refreshed values together.
pub(super) fn frame_presentation_white(
    had_prior_read: bool,
    prev_white: f32,
    current_white: f32,
) -> f32 {
    if had_prior_read {
        prev_white
    } else {
        current_white
    }
}

fn presentation_white(
    space: wgpu::SurfaceColorSpace,
    is_windows: bool,
    hdr_active: bool,
    white_nits: Option<f32>,
) -> f32 {
    if space == wgpu::SurfaceColorSpace::Bt2100Pq {
        white_nits.unwrap_or(203.0)
    } else if is_windows && hdr_active {
        white_nits.unwrap_or(80.0) / 80.0
    } else {
        1.0
    }
}

impl WindowHdr {
    pub(super) fn has_read(&self) -> bool {
        self.last_read.is_some()
    }

    pub(super) fn refresh(
        &mut self,
        _window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
        render: &RenderState,
        space: wgpu::SurfaceColorSpace,
    ) {
        if self
            .last_read
            .is_some_and(|t| t.elapsed() < REFRESH_INTERVAL)
        {
            return;
        }
        self.last_read = Some(Instant::now());
        #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
        let (headroom, white_nits, hdr_active) = {
            let info = surface.display_hdr_info(&render.adapter);
            let headroom = info.tone_map_headroom();
            let hdr_active = info
                .coarse
                .and_then(|c| c.high_dynamic_range)
                .unwrap_or_else(|| headroom.is_some_and(|h| h > 1.0));
            (
                headroom,
                info.luminance.and_then(|l| l.sdr_white_nits),
                hdr_active,
            )
        };
        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        let (headroom, white_nits, hdr_active) = {
            let previous = self.wayland.levels;
            let levels = self.wayland.read(_window);
            if levels != previous {
                self.set_metadata(&render.device, surface, space);
            }
            let headroom = levels.and_then(|l| l.headroom());
            (
                headroom,
                levels.map(|l| l.white as f32),
                headroom.is_some_and(|h| h > 1.0),
            )
        };
        self.headroom = headroom;
        let white_nits = white_nits.filter(|n| n.is_finite() && *n > 0.0);
        self.white_nits = white_nits;
        self.white = presentation_white(space, cfg!(windows), hdr_active, white_nits);
    }

    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
    pub(super) fn set_metadata(
        &self,
        device: &wgpu::Device,
        surface: &wgpu::Surface<'_>,
        space: wgpu::SurfaceColorSpace,
    ) {
        if let Some(levels) = self.wayland.levels
            && levels.headroom().is_some()
        {
            let submitted = crate::wayland_hdr::set_metadata(device, surface, Some(levels), space);
            self.metadata_submitted.set(submitted);
        } else if self.metadata_submitted.get() {
            // Previously submitted HDR metadata is now stale; overwrite with neutral SDR fallback.
            crate::wayland_hdr::set_metadata(device, surface, None, space);
            self.metadata_submitted.set(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{frame_presentation_white, presentation_white};
    use wgpu::SurfaceColorSpace;

    #[test]
    fn windows_scrgb_white_tracks_hdr_output_and_sdr_slider() {
        // Active Windows HDR output scales scRGB by `sdr_white_nits / 80.0`, even if the user
        // pushed the SDR brightness slider up to the display's peak (`headroom == 1.0`).
        assert!(
            (presentation_white(
                SurfaceColorSpace::ExtendedSrgbLinear,
                true,
                true,
                Some(280.0)
            ) - 3.5)
                .abs()
                < 1e-6,
            "280 nits SDR white should scale scRGB by 3.5x"
        );
        assert!(
            (presentation_white(
                SurfaceColorSpace::ExtendedSrgbLinear,
                true,
                true,
                Some(400.0)
            ) - 5.0)
                .abs()
                < 1e-6,
            "400 nits SDR white should scale scRGB by 5.0x"
        );
        // Inactive HDR output (HDR toggled off or window moved to SDR monitor) uses 1.0.
        assert!(
            (presentation_white(
                SurfaceColorSpace::ExtendedSrgbLinear,
                true,
                false,
                Some(280.0)
            ) - 1.0)
                .abs()
                < 1e-6,
            "SDR output must not apply Windows HDR scRGB scaling"
        );
        // Non-Windows scRGB (macOS EDR) stays at 1.0.
        assert!(
            (presentation_white(
                SurfaceColorSpace::ExtendedSrgbLinear,
                false,
                true,
                Some(280.0)
            ) - 1.0)
                .abs()
                < 1e-6,
            "non-Windows scRGB must stay at 1.0"
        );
        // BT.2100 PQ uses nits directly with a 203-nit fallback.
        assert!(
            (presentation_white(SurfaceColorSpace::Bt2100Pq, false, true, Some(250.0)) - 250.0)
                .abs()
                < 1e-6,
            "PQ should pass white nits through"
        );
        assert!(
            (presentation_white(SurfaceColorSpace::Bt2100Pq, false, true, None) - 203.0).abs()
                < 1e-6,
            "PQ without reported white nits should default to 203 nits"
        );
    }

    #[test]
    fn frame_presentation_white_keeps_headroom_and_white_paired_within_a_frame() {
        // First read on a fresh surface uses the newly measured white immediately (e.g. 3.5x on
        // Windows HDR or 203 nits on BT.2100 PQ) instead of flashing at 1.0.
        assert!(
            (frame_presentation_white(false, 1.0, 3.5) - 3.5).abs() < 1e-6,
            "initial read should apply measured Windows HDR white on frame 1"
        );
        assert!(
            (frame_presentation_white(false, 1.0, 203.0) - 203.0).abs() < 1e-6,
            "initial read should apply BT.2100 PQ white on frame 1"
        );
        // On a subsequent refresh where the SDR slider or display changed, the in-flight frame
        // was built against the previous headroom, so it keeps `prev_white`; the next repaint
        // then sees `prev_white == current_white == 5.0` together with the updated headroom.
        assert!(
            (frame_presentation_white(true, 1.0, 5.0) - 1.0).abs() < 1e-6,
            "in-flight frame must keep previous white paired with previous headroom"
        );
        assert!(
            (frame_presentation_white(true, 5.0, 5.0) - 5.0).abs() < 1e-6,
            "next repaint applies the updated white once UI has read the updated headroom"
        );
    }
}
