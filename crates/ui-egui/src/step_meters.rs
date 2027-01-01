//! The Audio Meters after a step of the playhead (#5258): the sound at the new frame, mixed on a thread of its own, so
//! it needs no output device and plays nothing.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use filmcraft_project::ItemId;
use filmcraft_render::mixer::{MeasuredSources, mix_graph};
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};

/// How long the level at a frame stays readable, in seconds.
const SHOWN_S: f32 = 1.0;

/// The peak of each channel, per strip.
pub(crate) type Peaks = Vec<(u64, Vec<f32>)>;
/// A time in a sequence of an open project.
struct Place {
    project: Arc<()>,
    sequence: Option<ItemId>,
    playhead: Tick,
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.project, &other.project) && (self.sequence, self.playhead) == (other.sequence, other.playhead)
    }
}

/// Mixes the sound at one frame.
type Mix = Box<dyn FnOnce() -> Peaks + Send>;

#[derive(Default)]
pub struct StepMeters {
    steps: Arc<Mutex<Steps>>,
    shown_for: f32,
    /// Where the newest step went.
    place: Option<Place>,
}

#[derive(Default)]
struct Steps {
    /// The newest step, until the mixing thread takes it.
    next: Option<Mix>,
    /// Whether a thread mixes; it ends under the lock, so no step is left behind.
    mixing: bool,
    /// The levels at the newest step, until the meters take them.
    peaks: Option<Peaks>,
}

impl StepMeters {
    /// Whether the meters show the frame stepped to; `dt` is the time since the last call. Not any more once the
    /// playhead left `place` some other way, even when it comes back.
    fn showing(&mut self, dt: f32, place: Place) -> bool {
        if self.place != Some(place) {
            self.place = None;
            self.shown_for = 0.0;
            return false;
        }
        self.shown_for = if lock(&self.steps).mixing { SHOWN_S } else { (self.shown_for - dt).max(0.0) };
        self.shown_for > 0.0
    }

    /// The levels at the frame stepped to, once; none while the playhead is not at that `place`.
    fn take(&self, place: Place) -> Option<Peaks> {
        lock(&self.steps).peaks.take().filter(|_| self.place == Some(place))
    }

    /// Has `mix` run next for the step to `place`, instead of an older step that still waits.
    fn meter(&mut self, place: Place, mix: Mix) {
        self.place = Some(place);
        self.shown_for = SHOWN_S;
        let mut steps = lock(&self.steps);
        steps.next = Some(mix);
        steps.peaks = None;
        if std::mem::replace(&mut steps.mixing, true) {
            return;
        }
        drop(steps);
        let steps = self.steps.clone();
        // the web has no threads: it mixes here
        if cfg!(target_arch = "wasm32") {
            mix_steps(&steps);
        } else {
            std::thread::spawn(move || mix_steps(&steps));
        }
    }
}

fn lock(steps: &Mutex<Steps>) -> MutexGuard<'_, Steps> {
    steps.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Mixes until no step waits, and keeps the levels of the newest one.
fn mix_steps(steps: &Mutex<Steps>) {
    while let Some(mix) = next_step(steps) {
        // after a mix that panics, the next step still gets its level
        let peaks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(mix)).unwrap_or_default();
        let mut steps = lock(steps);
        if steps.next.is_none() {
            steps.peaks = Some(peaks);
        }
    }
}

fn next_step(steps: &Mutex<Steps>) -> Option<Mix> {
    let mut steps = lock(steps);
    let next = steps.next.take();
    steps.mixing = next.is_some();
    next
}

impl FilmcraftApp {
    /// Shows the sound at the playhead in the Audio Meters, after a command stepped it there.
    pub(crate) fn meter_step(&mut self) {
        let shown = [PanelKind::AudioMeters, PanelKind::AudioTrackMixer].iter().any(|panel| self.ui.dock.is_visible(*panel) && !self.is_covered(*panel));
        if !shown || self.ui.mode != crate::state::Mode::Edit {
            return;
        }
        if let Some(mix) = self.mix_at_playhead() {
            self.step_meters.meter(self.place(), mix);
        }
    }

    /// Whether the meters show the frame stepped to; `dt` is the time since the last call.
    pub(crate) fn shows_step(&mut self, dt: f32) -> bool {
        self.step_meters.showing(dt, self.place())
    }

    /// Whether another panel is maximized over `panel`. Floating panels stay visible.
    fn is_covered(&self, panel: PanelKind) -> bool {
        let docked = |panel| self.ui.dock.is_docked(panel);
        docked(panel) && self.ui.keys.maximized.is_some_and(|maximized| maximized != panel && docked(maximized))
    }

    /// The levels at the frame stepped to, once; none while the playhead is elsewhere.
    pub(crate) fn take_step(&self) -> Option<Peaks> {
        self.step_meters.take(self.place())
    }

    fn place(&self) -> Place {
        Place { project: self.session.project_instance.clone(), sequence: self.session.state.active_sequence, playhead: self.session.playhead() }
    }

    fn mix_at_playhead(&self) -> Option<Mix> {
        let id = self.session.state.active_sequence?;
        let rate = self.session.active_sequence()?.settings.sample_rate;
        // only the samples of this frame: with more, a sound shows before its first frame
        let playhead = self.session.playhead();
        let start = playhead.to_units_floor(i64::from(rate));
        let end = (playhead + self.session.sequence_rate().frame_duration()).to_units_floor(i64::from(rate));
        let frames = (end - start).max(1) as usize;
        let project = self.session.project.clone();
        let sources = self.session.media.provider(project.clone(), self.session.services.clone());
        // Its own meters: those of playback add up over several blocks. A rendered audio preview has none.
        let meters = self.session.previews.live.with_own_meters();
        Some(Box::new(move || {
            if let Some(sequence) = project.sequence(id) {
                mix_graph(&project, sequence, start, frames, &MeasuredSources(&sources), Some(&meters));
            }
            meters.take_meters().into_iter().map(|(strip, peaks)| (strip.0, peaks)).collect()
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Sender, channel};

    use super::*;

    impl StepMeters {
        pub(crate) fn is_mixing(&self) -> bool {
            lock(&self.steps).mixing
        }
    }

    /// Steps to `place` with a mix of level 1 that is under way and ends when the returned sender is used.
    fn step_with_a_held_mix(meters: &mut StepMeters, place: Place) -> Sender<()> {
        let (release, held) = channel::<()>();
        let (start, started) = channel::<()>();
        meters.meter(
            place,
            Box::new(move || {
                start.send(()).unwrap();
                held.recv().unwrap();
                vec![(1, vec![1.0])]
            }),
        );
        started.recv().unwrap();
        release
    }

    /// Levels that are ready only after the playhead was moved away are dropped, also when it is back by then.
    #[test]
    fn a_late_level_is_dropped_once_the_playhead_has_moved() {
        let project = Arc::new(());
        let place = |playhead| Place { project: project.clone(), sequence: None, playhead: Tick(playhead) };
        for back in [false, true] {
            let mut meters = StepMeters::default();
            let release = step_with_a_held_mix(&mut meters, place(1));
            assert!(!meters.showing(0.0, place(2)));
            let now = if back { 1 } else { 2 };
            assert!(!meters.showing(0.0, place(now)));
            release.send(()).unwrap();
            while meters.is_mixing() {
                std::thread::yield_now();
            }
            assert!(!meters.showing(0.0, place(now)));
            assert_eq!(meters.take(place(now)), None, "back: {back}");
        }
    }

    /// A mix that panics shows nothing, and the step after it shows its level.
    #[test]
    fn a_step_after_a_failed_mix_shows_its_level() {
        let project = Arc::new(());
        let place = || Place { project: project.clone(), sequence: None, playhead: Tick::ZERO };
        let mut meters = StepMeters::default();
        let mut after = |mix: Mix| {
            meters.meter(place(), mix);
            let started = std::time::Instant::now();
            while meters.is_mixing() {
                assert!(started.elapsed().as_secs() < 20, "the mix never ends");
                std::thread::yield_now();
            }
            meters.take(place())
        };
        assert_eq!(after(Box::new(|| panic!("a mix that fails"))), Some(Vec::new()));
        assert_eq!(after(Box::new(|| vec![(1, vec![0.5])])), Some(vec![(1, vec![0.5])]));
    }

    /// A step taken while an older one is mixed shows its own level, whatever the older one finds.
    #[test]
    fn the_newest_step_shows_its_own_level() {
        let project = Arc::new(());
        let place = || Place { project: project.clone(), sequence: None, playhead: Tick::ZERO };
        let mut meters = StepMeters::default();
        let release = step_with_a_held_mix(&mut meters, place());
        meters.meter(place(), Box::new(|| vec![(1, vec![0.5])]));
        meters.meter(place(), Box::new(|| vec![(1, vec![0.1])]));
        assert_eq!(meters.take(place()), None);
        release.send(()).unwrap();
        while meters.showing(0.0, place()) && meters.is_mixing() {
            std::thread::yield_now();
        }
        assert_eq!(meters.take(place()), Some(vec![(1, vec![0.1])]));
        assert_eq!(meters.take(place()), None, "once");
        assert!(meters.showing(0.5, place()) && !meters.showing(0.6, place()), "the level stays for a second");
    }
}
