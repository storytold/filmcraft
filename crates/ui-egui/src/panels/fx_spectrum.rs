//! The live spectrum behind a parametric equaliser's curve in the Track Fx Editor.
//!
//! While an editor shows a track insert's parametric equaliser, the mixer taps the signal into and
//! out of that insert ([`filmcraft_render::mixer::LiveMix::watch`]); each frame this reads the
//! window that ends at the playhead, analyses it ([`filmcraft_audio_dsp::spectrum`]) and smooths it.
//! When playback stops the levels and held peaks fall to nothing. The picture never changes the
//! sound. Clip effects are not tapped yet, so the Clip Fx Editor shows the curve alone.
//!
//! Automation ids: `fxEditor.parametric_eq.spectrum.show` (spectrum on/off) and
//! `fxEditor.parametric_eq.spectrum.input` (before the EQ instead of after it); both are
//! `UiState::fx_spectrum_hidden` / `fx_spectrum_input`.

use std::ops::RangeInclusive;

use filmcraft_audio_dsp::spectrum::{FFT_SIZE, SpectrumAnalyzer, SpectrumBallistics};
use filmcraft_render::mixer::{EffectTap, TapKey};

use super::audio_fx_editor::FxTarget;
use crate::FilmcraftApp;

/// Display bands across the editor's frequency axis.
const BANDS: usize = 160;
/// The spectrum's own scale (dB relative to full scale), from the plot's bottom to its top.
pub(crate) const RANGE_DB: RangeInclusive<f64> = -90.0..=0.0;
/// The `data.series` colour of the spectrum: a hue apart from the curve's (series 5), so the held
/// peak line never reads as the EQ curve.
pub(crate) const SERIES: u8 = 3;

/// One editor's analyser: the analysis at the sequence's sample rate, its smoothing and the
/// points it draws.
pub(crate) struct Spectrum {
    sample_rate: u32,
    /// Which side of the insert the levels came from: switching sides starts the smoothing afresh.
    input: bool,
    analyzer: SpectrumAnalyzer,
    ballistics: SpectrumBallistics,
    window: Vec<f32>,
    fresh: Vec<f32>,
    /// The UI pass last stepped: the editors are synced more than once a frame.
    pass: Option<u64>,
    /// `[frequency, dB]` of each band, and of its held peak.
    pub(crate) levels: Vec<[f64; 2]>,
    pub(crate) peaks: Vec<[f64; 2]>,
}

impl Spectrum {
    fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            input: false,
            analyzer: SpectrumAnalyzer::new(sample_rate, BANDS),
            ballistics: SpectrumBallistics::new(BANDS),
            window: vec![0.0; FFT_SIZE],
            fresh: vec![0.0; BANDS],
            pass: None,
            levels: Vec::new(),
            peaks: Vec::new(),
        }
    }

    /// One frame of `dt` seconds: the window of `tap` ending at sample `end` while playing, or
    /// nothing (the levels fall). Returns whether anything is left to draw.
    fn step(&mut self, tap: Option<&EffectTap>, input: bool, end: Option<i64>, dt: f32) -> bool {
        if input != self.input {
            self.input = input;
            self.ballistics = SpectrumBallistics::new(BANDS);
        }
        let fresh = match (tap, end) {
            (Some(tap), Some(end)) => {
                let ring = if input { &tap.input } else { &tap.output };
                // a window the mixer has not reached (just after a seek) shows nothing new
                (ring.read(end, &mut self.window) > 0).then(|| {
                    self.analyzer.analyze(&self.window, &mut self.fresh);
                    &self.fresh[..]
                })
            }
            _ => None,
        };
        self.ballistics.update(fresh, dt);
        let at = |values: &[f32]| self.analyzer.frequencies().iter().zip(values).map(|(f, v)| [*f, f64::from(*v)]).collect();
        self.levels = at(self.ballistics.levels());
        self.peaks = at(self.ballistics.peaks());
        !self.ballistics.settled()
    }
}

/// What a parametric equaliser editor needs from its analyser this frame.
pub(crate) struct SpectrumPicture {
    pub(crate) levels: Vec<[f64; 2]>,
    pub(crate) peaks: Vec<[f64; 2]>,
}

/// A spectrum toggle the editor reported: `(input side, on)`.
pub(crate) type SpectrumToggle = (bool, bool);

/// The insert an editor's target analyses, when it shows a parametric equaliser.
pub(crate) fn tap_key(target: &FxTarget, effect: &str) -> Option<TapKey> {
    match target {
        FxTarget::Insert { strip, slot } if effect == "parametric_eq" => Some(TapKey { strip: filmcraft_project::TrackId(*strip), slot: *slot }),
        _ => None,
    }
}

/// Step one editor's analyser for this frame: `state` is the editor's, created on first use and
/// dropped while the spectrum is hidden. Returns the picture to draw, if any is left.
pub(crate) fn step(app: &FilmcraftApp, ctx: &egui::Context, key: TapKey, state: &mut Option<Spectrum>) -> Option<SpectrumPicture> {
    if app.ui.fx_spectrum_hidden {
        *state = None;
        return None;
    }
    let sample_rate = app.session.active_sequence().map_or(48_000, |seq| seq.settings.sample_rate);
    let spectrum = match state {
        Some(s) if s.sample_rate == sample_rate => s,
        _ => state.insert(Spectrum::new(sample_rate)),
    };
    let pass = ctx.cumulative_pass_nr();
    let moving = if spectrum.pass == Some(pass) {
        !spectrum.ballistics.settled()
    } else {
        spectrum.pass = Some(pass);
        let tap = app.session.previews.live.effect_tap(key);
        let end = app.playback.playing.then(|| app.session.playhead().to_units_floor(i64::from(sample_rate)));
        let dt = ctx.input(|i| i.stable_dt);
        spectrum.step(tap.as_deref(), app.ui.fx_spectrum_input, end, dt)
    };
    if !moving {
        return None;
    }
    ctx.request_repaint();
    Some(SpectrumPicture { levels: spectrum.levels.clone(), peaks: spectrum.peaks.clone() })
}

/// Apply the toggles the editors reported.
pub(crate) fn apply_toggles(app: &mut FilmcraftApp, toggles: Vec<SpectrumToggle>) {
    for (input, on) in toggles {
        if input {
            app.ui.fx_spectrum_input = on;
        } else {
            app.ui.fx_spectrum_hidden = !on;
        }
    }
}
