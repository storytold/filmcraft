//! Vulkan presentation for the Program monitor on Windows and opt-in Linux benchmarks.
mod benchmark;
use crate::frames::FrameServer;
use benchmark::{Benchmark, Mode};
use craft::platform::pacing::FrameCap;
use eframe::{SurfaceConfig, wgpu};
use std::time::{Duration, Instant};

const MAILBOX: SurfaceConfig = SurfaceConfig { present_mode: wgpu::PresentMode::Mailbox, ..SurfaceConfig::HIGH_THROUGHPUT };
const MONITOR_RECHECK: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(crate) struct Presentation {
    supported: Option<bool>,
    pacing: Option<(u32, FrameCap)>,
    last_monitor_check: Option<Instant>,
    active: bool,
    reserved: bool,
    pub(crate) benchmark: Benchmark,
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
    pub(crate) fn from_env() -> Self {
        let mut state = Self::default();
        state.benchmark.mode = Mode::parse(std::env::var("FILMCRAFT_PLAYBACK_BENCH").ok().as_deref());
        state
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    pub(crate) fn before_input(&mut self, frames: &FrameServer, worker: Option<&crate::program_worker::Worker>) {
        if std::mem::take(&mut self.reserved) {
            frames.resume_after_surface();
            if let Some(worker) = worker {
                worker.resume_after_surface();
            }
        }
    }

    pub(crate) fn update(
        &mut self,
        frame: &mut eframe::Frame,
        eligible: bool,
        missed_refreshes: u64,
        frames: &FrameServer,
        worker: Option<&crate::program_worker::Worker>,
        ctx: &egui::Context,
    ) {
        // Normal Linux sessions keep the host's presentation policy.
        if cfg!(target_os = "linux") && !self.benchmark.enabled() {
            return;
        }
        let Some(current) = frame.wgpu_surface_config() else { return };
        // eframe configures after the final UI pass. Yield just this paint
        // to the surface, then wake the worker on the next native frame.
        let mut reserved = false;
        let next = self.transition(
            current,
            eligible,
            missed_refreshes,
            || supports_mailbox(frame),
            || frame.winit_window().and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz()),
            || {
                ctx.request_repaint();
                if !frames.reserve_surface() {
                    return false;
                }
                if worker.is_some_and(|w| !w.reserve_surface()) {
                    frames.resume_after_surface();
                    return false;
                }
                reserved = true;
                true
            },
        );
        self.reserved |= reserved;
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
        reserve: impl FnOnce() -> bool,
    ) -> Option<SurfaceConfig> {
        // Leave smooth playback alone. A missing decoded picture cannot be fixed
        // by presenting more frequently. The meter resets for each new play.
        if self.active {
            if current != MAILBOX {
                self.active = false;
                self.pacing = None;
                return None;
            }
            if !eligible || (!self.benchmark.enabled() && missed_refreshes == 0) {
                if reserve() {
                    self.active = false;
                    self.pacing = None;
                    return Some(SurfaceConfig::LOW_LATENCY);
                }
            } else if !self.benchmark.enabled() {
                self.follow_monitor(Instant::now(), refresh);
            }
            return None;
        }
        if !eligible
            || (!self.benchmark.enabled() && missed_refreshes < 2)
            || current != SurfaceConfig::LOW_LATENCY
            || !*self.supported.get_or_insert_with(supported)
            || !reserve()
        {
            return None;
        }
        match self.benchmark.mode {
            Mode::Normal => self.follow_monitor(Instant::now(), refresh),
            Mode::Hz240 => self.pacing = Some((240, FrameCap::new(240))),
            Mode::Unlimited => self.pacing = None,
        }
        self.active = true;
        Some(MAILBOX)
    }

    /// The window can move between displays or change refresh rate mid-play.
    /// Avoid a native monitor query every paint and preserve the pacing clock
    /// across unchanged rates or a temporarily missing monitor while dragging.
    fn follow_monitor(&mut self, now: Instant, refresh: impl FnOnce() -> Option<u32>) {
        if self.pacing.is_some() && self.last_monitor_check.is_some_and(|last| now.saturating_duration_since(last) < MONITOR_RECHECK) {
            return;
        }
        self.last_monitor_check = Some(now);
        let reported = refresh().filter(|&rate| rate > 0).map(|rate| (rate.saturating_add(500) / 1000).clamp(60, 240));
        let target = reported.or_else(|| self.limit()).unwrap_or(60);
        if self.limit() != Some(target) {
            self.pacing = Some((target, FrameCap::new(target)));
        }
    }

    pub(crate) fn limit(&self) -> Option<u32> {
        self.pacing.as_ref().map(|(fps, _)| *fps)
    }

    /// Pace once per native frame before sampling the playback clock.
    /// Normal playback skips the wait for input. A fixed benchmark rate
    /// also paces input frames. No layout pass or GPU lock spans the wait.
    pub(crate) fn pace(&mut self, raw: &egui::RawInput) {
        if (raw.events.is_empty() || self.benchmark.enabled())
            && let Some((_, cap)) = self.pacing.as_mut()
        {
            cap.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAILBOX, Mode, Presentation, SurfaceConfig};

    #[test]
    fn benchmark_bypasses_the_monitor_rate_only_during_eligible_playback() {
        for (setting, expected) in [("240", Some(240)), ("unlimited", None)] {
            let mut p = Presentation::default();
            p.benchmark.mode = Mode::parse(Some(setting));
            let original = SurfaceConfig::LOW_LATENCY;
            assert_eq!(p.transition(original, false, 0, || unreachable!(), || unreachable!(), || true), None);
            assert_eq!(p.transition(original, true, 0, || true, || unreachable!(), || true), Some(MAILBOX));
            assert!(p.active());
            assert_eq!(p.limit(), expected);
            assert_eq!(p.transition(MAILBOX, true, 0, || unreachable!(), || unreachable!(), || true), None);
            assert_eq!(p.transition(MAILBOX, false, 0, || unreachable!(), || unreachable!(), || true), Some(original));
            assert!(!p.active());
            assert!(p.limit().is_none());
        }
        let mut p = Presentation::default();
        p.benchmark.mode = Mode::parse(Some("unlimited"));
        assert!(p.transition(SurfaceConfig::LOW_LATENCY, true, 0, || false, || unreachable!(), || true).is_none());
        assert!(!p.active());
        p.benchmark.mode = Mode::parse(Some("invalid"));
        assert!(!p.benchmark.enabled());
    }

    #[test]
    fn active_playback_follows_the_monitor_without_reconfiguring_the_surface() {
        let mut p = Presentation::default();
        let initial = SurfaceConfig::LOW_LATENCY;
        assert_eq!(p.transition(initial, true, 5, || true, || Some(60_000), || true), Some(MAILBOX));
        assert_eq!(p.limit(), Some(60));
        let first = p.last_monitor_check.unwrap();
        p.follow_monitor(first, || unreachable!("a second paint must reuse the sample"));
        p.last_monitor_check = first.checked_sub(super::MONITOR_RECHECK);
        assert_eq!(p.transition(MAILBOX, true, 7, || unreachable!(), || Some(143_980), || unreachable!()), None);
        assert_eq!(p.limit(), Some(144));
        let moved = p.last_monitor_check.unwrap();
        p.follow_monitor(moved + super::MONITOR_RECHECK, || None);
        assert_eq!(p.limit(), Some(144), "keep the previous rate during a transient monitor loss");
        p.follow_monitor(moved + super::MONITOR_RECHECK * 2, || Some(59_940));
        assert_eq!(p.limit(), Some(60));
        assert!(p.active());
    }

    #[test]
    fn busy_queue_defers_both_mode_changes_without_changing_pacing() {
        let mut p = Presentation::default();
        let initial = SurfaceConfig::LOW_LATENCY;
        assert_eq!(p.transition(initial, true, 5, || true, || unreachable!(), || false), None);
        assert!(!p.active());
        assert_eq!(p.transition(initial, true, 5, || unreachable!(), || None, || true), Some(MAILBOX));
        assert_eq!(p.transition(MAILBOX, false, 5, || unreachable!(), || unreachable!(), || false), None);
        assert!(p.active());
        assert_eq!(p.transition(MAILBOX, false, 5, || unreachable!(), || unreachable!(), || true), Some(initial));
    }

    #[test]
    fn only_a_starved_play_changes_the_surface_and_stopping_restores_it() {
        let mut p = Presentation::default();
        let initial = SurfaceConfig::LOW_LATENCY;
        assert_eq!(p.transition(initial, true, 0, || unreachable!(), || unreachable!(), || true), None);
        assert_eq!(p.transition(initial, true, 5, || true, || Some(119_880), || true), Some(MAILBOX));
        assert_eq!(p.limit(), Some(120));
        assert_eq!(p.transition(MAILBOX, true, 7, || unreachable!(), || unreachable!(), || true), None);
        assert_eq!(p.transition(MAILBOX, false, 7, || unreachable!(), || unreachable!(), || true), Some(initial));
        assert!(p.limit().is_none());
    }

    #[test]
    fn no_override_on_unsupported_or_host_managed_surfaces() {
        let mut p = Presentation::default();
        assert_eq!(p.transition(SurfaceConfig::HIGH_THROUGHPUT, true, 5, || unreachable!(), || unreachable!(), || true), None);
        assert_eq!(p.transition(SurfaceConfig::LOW_LATENCY, true, 5, || false, || unreachable!(), || true), None);
        assert!(p.limit().is_none());
        let mut p = Presentation::default();
        assert!(p.transition(SurfaceConfig::LOW_LATENCY, true, 5, || true, || None, || true).is_some());
        assert_eq!(p.transition(SurfaceConfig::HIGH_THROUGHPUT, false, 5, || unreachable!(), || unreachable!(), || true), None);
        assert!(p.limit().is_none());
    }
}
