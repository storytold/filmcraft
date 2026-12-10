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
        }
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
        if let Some(levels) = self.wayland.levels {
            crate::wayland_hdr::set_metadata(device, surface, levels, space);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::presentation_white;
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
}
