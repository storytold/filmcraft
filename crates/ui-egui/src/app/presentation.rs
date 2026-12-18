//! Windows Vulkan presentation for the Program monitor.
use craft::platform::pacing::FrameCap;
use eframe::{SurfaceConfig, wgpu};

const MAILBOX: SurfaceConfig = SurfaceConfig { present_mode: wgpu::PresentMode::Mailbox, ..SurfaceConfig::HIGH_THROUGHPUT };

#[derive(Default)]
pub(crate) struct Presentation {
    supported: Option<bool>,
    pacing: Option<(u32, FrameCap)>,
}

fn supports_mailbox(frame: &eframe::Frame) -> bool {
    let (Some(state), Some(window)) = (frame.wgpu_render_state(), frame.winit_window()) else {
        return false;
    };
    if state.adapter.get_info().backend != wgpu::Backend::Vulkan {
        return false;
    }
    // eframe owns the swapchain. Query this window and adapter without configuring
    // a second swapchain or changing the adapter selected by the host.
    state
        .instance
        .create_surface(window.clone())
        .is_ok_and(|surface| surface.get_capabilities(&state.adapter).present_modes.contains(&wgpu::PresentMode::Mailbox))
}

impl Presentation {
    pub(crate) fn update(&mut self, frame: &mut eframe::Frame, eligible: bool, missed_refreshes: u64) {
        let Some(current) = frame.wgpu_surface_config() else { return };
        let next = self.transition(
            current,
            eligible,
            missed_refreshes,
            || supports_mailbox(frame),
            || frame.winit_window().and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz()),
        );
        if let Some(config) = next {
            frame.set_wgpu_surface_config(config);
        }
    }

    fn transition(
        &mut self,
        current: SurfaceConfig,
        eligible: bool,
        missed_refreshes: u64,
        supported: impl FnOnce() -> bool,
        refresh: impl FnOnce() -> Option<u32>,
    ) -> Option<SurfaceConfig> {
        // Leave smooth playback alone. A missing decoded picture cannot be fixed
        // by presenting more frequently. The meter resets for each new play.
        if self.pacing.is_some() {
            if current != MAILBOX {
                self.pacing = None;
                return None;
            }
            if !eligible || missed_refreshes == 0 {
                self.pacing = None;
                return Some(SurfaceConfig::LOW_LATENCY);
            }
            return None;
        }
        if !eligible || missed_refreshes < 2 || current != SurfaceConfig::LOW_LATENCY || !*self.supported.get_or_insert_with(supported) {
            return None;
        }
        let fps = ((refresh().unwrap_or(60_000).saturating_add(500)) / 1000).clamp(60, 240);
        self.pacing = Some((fps, FrameCap::new(fps)));
        Some(MAILBOX)
    }

    pub(crate) fn limit(&self) -> Option<u32> {
        self.pacing.as_ref().map(|(fps, _)| *fps)
    }

    /// Pace once per native frame before sampling the playback clock. Never
    /// delay input, wait inside a layout pass or hold a decoder or GPU lock.
    pub(crate) fn pace(&mut self, raw: &egui::RawInput) {
        if raw.events.is_empty()
            && let Some((_, cap)) = self.pacing.as_mut()
        {
            cap.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAILBOX, Presentation, SurfaceConfig};

    #[test]
    fn only_a_starved_play_changes_the_surface_and_stopping_restores_it() {
        let mut p = Presentation::default();
        let initial = SurfaceConfig::LOW_LATENCY;
        assert_eq!(p.transition(initial, true, 0, || unreachable!(), || unreachable!()), None);
        assert_eq!(p.transition(initial, true, 5, || true, || Some(119_880)), Some(MAILBOX));
        assert_eq!(p.limit(), Some(120));
        assert_eq!(p.transition(MAILBOX, true, 7, || unreachable!(), || unreachable!()), None);
        assert_eq!(p.transition(MAILBOX, false, 7, || unreachable!(), || unreachable!()), Some(initial));
        assert!(p.limit().is_none());
    }

    #[test]
    fn no_override_on_unsupported_or_host_managed_surfaces() {
        let mut p = Presentation::default();
        assert_eq!(p.transition(SurfaceConfig::HIGH_THROUGHPUT, true, 5, || unreachable!(), || unreachable!()), None);
        assert_eq!(p.transition(SurfaceConfig::LOW_LATENCY, true, 5, || false, || unreachable!()), None);
        assert!(p.limit().is_none());
        let mut p = Presentation::default();
        assert!(p.transition(SurfaceConfig::LOW_LATENCY, true, 5, || true, || None).is_some());
        assert_eq!(p.transition(SurfaceConfig::HIGH_THROUGHPUT, false, 5, || unreachable!(), || unreachable!()), None);
        assert!(p.limit().is_none());
    }
}
