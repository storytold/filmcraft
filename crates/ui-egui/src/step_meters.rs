//! The Audio Meters after a step of the playhead (#5258): the sound at the new frame, mixed on a thread of its own, so
//! it needs no output device and plays nothing.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use filmcraft_project::ItemId;
use filmcraft_render::mixer::mix_graph;
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};
use crate::scrub::GRAIN_S;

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
    /// playhead left `place` some other way.
    fn showing(&mut self, dt: f32, place: Place) -> bool {
        if self.place != Some(place) {
            self.shown_for = 0.0;
            return false;
        }
        self.shown_for = if lock(&self.steps).mixing { SHOWN_S } else { (self.shown_for - dt).max(0.0) };
        self.shown_for > 0.0
    }

    /// The levels at the frame stepped to, once.
    fn take(&self) -> Option<Peaks> {
        lock(&self.steps).peaks.take()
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
        let peaks = mix();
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
        let shown = [PanelKind::AudioMeters, PanelKind::AudioTrackMixer].iter().any(|panel| self.ui.dock.is_visible(*panel));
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

    /// The levels at the frame stepped to, once; none while the playhead is elsewhere.
    pub(crate) fn take_step(&self) -> Option<Peaks> {
        self.step_meters.take().filter(|_| self.step_meters.place == Some(self.place()))
    }

    fn place(&self) -> Place {
        Place { project: self.session.project_instance.clone(), sequence: self.session.state.active_sequence, playhead: self.session.playhead() }
    }

    fn mix_at_playhead(&self) -> Option<Mix> {
        let id = self.session.state.active_sequence?;
        let rate = self.session.active_sequence()?.settings.sample_rate;
        let start = self.session.playhead().to_units_floor(i64::from(rate));
        let frames = (GRAIN_S * f64::from(rate)) as usize;
        let project = self.session.project.clone();
        let sources = self.session.media.provider(project.clone(), self.session.services.clone());
        // Its own meters: those of playback add up over several blocks. A rendered audio preview has none.
        let meters = self.session.previews.live.with_own_meters();
        Some(Box::new(move || {
            if let Some(sequence) = project.sequence(id) {
                mix_graph(&project, sequence, start, frames, &sources, Some(&meters));
            }
            meters.take_meters().into_iter().map(|(strip, peaks)| (strip.0, peaks)).collect()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl StepMeters {
        pub(crate) fn is_mixing(&self) -> bool {
            lock(&self.steps).mixing
        }
    }

    /// A step taken while an older one is mixed shows its own level, whatever the older one finds.
    #[test]
    fn the_newest_step_shows_its_own_level() {
        let project = Arc::new(());
        let place = || Place { project: project.clone(), sequence: None, playhead: Tick::ZERO };
        let mut meters = StepMeters::default();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (start, started) = std::sync::mpsc::channel::<()>();
        meters.meter(
            place(),
            Box::new(move || {
                start.send(()).unwrap();
                held.recv().unwrap();
                vec![(1, vec![1.0])]
            }),
        );
        started.recv().unwrap();
        meters.meter(place(), Box::new(|| vec![(1, vec![0.5])]));
        meters.meter(place(), Box::new(|| vec![(1, vec![0.1])]));
        assert_eq!(meters.take(), None);
        release.send(()).unwrap();
        while meters.showing(0.0, place()) && meters.is_mixing() {
            std::thread::yield_now();
        }
        assert_eq!(meters.take(), Some(vec![(1, vec![0.1])]));
        assert_eq!(meters.take(), None, "once");
        assert!(meters.showing(0.5, place()) && !meters.showing(0.6, place()), "the level stays for a second");
    }
}
