//! The Audio Meters after a step of the playhead (#5258): the sound at the new frame, mixed on a thread of its own, so
//! it needs no output device and plays nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use filmcraft_project::ItemId;

use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};
use crate::scrub::GRAIN_S;

/// How long the mixing thread waits for another step before it ends.
const IDLE: Duration = Duration::from_secs(2);
/// How long the level at a frame stays readable, in seconds.
const SHOWN_S: f32 = 1.0;

type Mix = Box<dyn FnMut(i64, &mut [f32], usize) + Send>;

#[derive(Default)]
pub struct StepMeters {
    /// The sequence the mixing thread mixes, and the samples to mix from.
    steps: Option<(ItemId, Sender<i64>)>,
    mixing: Arc<AtomicBool>,
    shown_for: f32,
}

impl StepMeters {
    /// Whether the meters show a frame stepped to; `dt` is the time since the last call.
    pub(crate) fn showing(&mut self, dt: f32) -> bool {
        self.shown_for = if self.mixing.load(Ordering::Acquire) { SHOWN_S } else { (self.shown_for - dt).max(0.0) };
        self.shown_for > 0.0
    }

    /// Hands `cursor` to the thread that mixes `sequence`, or starts one with `mix`.
    fn meter(&mut self, sequence: ItemId, cursor: i64, frames: usize, mix: impl FnOnce() -> Mix) {
        self.mixing.store(true, Ordering::Release);
        self.shown_for = SHOWN_S;
        if self.steps.as_ref().is_some_and(|(id, steps)| *id == sequence && steps.send(cursor).is_ok()) {
            return;
        }
        let (steps, cursors) = channel();
        let _ = steps.send(cursor);
        let mixer = Mixer { mix: mix(), cursors, mixing: self.mixing.clone(), block: vec![0.0; frames * 2] };
        self.steps = Some((sequence, steps));
        mixer.start();
    }
}

struct Mixer {
    mix: Mix,
    cursors: Receiver<i64>,
    mixing: Arc<AtomicBool>,
    block: Vec<f32>,
}

impl Mixer {
    fn start(mut self) {
        // the web has no threads: it mixes the one step here
        if cfg!(target_arch = "wasm32") {
            self.mix_next();
        } else {
            std::thread::spawn(move || while self.mix_next() {});
        }
    }

    /// Mixes at the newest step, which fills the meters. Returns false when none came.
    fn mix_next(&mut self) -> bool {
        let Ok(first) = self.cursors.recv_timeout(IDLE) else { return false };
        let cursor = self.cursors.try_iter().last().unwrap_or(first);
        (self.mix)(cursor, &mut self.block, 2);
        self.mixing.store(false, Ordering::Release);
        true
    }
}

impl FilmcraftApp {
    /// Shows the sound at the playhead in the Audio Meters, after a command stepped it there.
    pub(crate) fn meter_step(&mut self) {
        let shown = [PanelKind::AudioMeters, PanelKind::AudioTrackMixer].iter().any(|panel| self.ui.dock.is_visible(*panel));
        if !shown || self.ui.mode != crate::state::Mode::Edit {
            return;
        }
        let (Some(id), Some(sequence)) = (self.session.state.active_sequence, self.session.active_sequence()) else { return };
        let rate = sequence.settings.sample_rate;
        let cursor = self.session.playhead().to_units_floor(i64::from(rate));
        let session = &self.session;
        self.step_meters.meter(id, cursor, (GRAIN_S * f64::from(rate)) as usize, || Box::new(crate::audio::scrub_mix(session, id, rate)));
    }
}
